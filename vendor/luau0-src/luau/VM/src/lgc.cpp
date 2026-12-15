// This file is part of the Luau programming language and is licensed under MIT License; see LICENSE.txt for details
// This code is based on Lua 5.x implementation licensed under MIT License; see lua_LICENSE.txt for details
#include "lgc.h"

#include "Luau/BytecodeUtils.h"

#include <algorithm>
#include <mutex>
#include <new>
#include <unordered_map>
#include <vector>
#include <stdlib.h>
#include <stddef.h>

#include "lobject.h"
#include "lstate.h"
#include "ltable.h"
#include "lfunc.h"
#include "lstring.h"
#include "ldo.h"
#include "lmem.h"
#include "ludata.h"
#include "lbuffer.h"
#include "lclass.h"
#include "lprofile.h"

#include <string.h>

#include <cstddef>

LUAU_FASTFLAGVARIABLE(LuauGcTraceUdata)
LUAU_FLAGVERSION(LuauGcTraceUdata, 5)
LUAU_DYNAMIC_FASTFLAGVARIABLE(LuauGcHeapShrinkFix, false)
LUAU_FASTFLAGVARIABLE(LuauRuntimeFeedback)
LUAU_FLAGVERSION(LuauRuntimeFeedback, 2)

/*
 * Luau uses an incremental non-generational non-moving mark&sweep garbage collector.
 *
 * The collector runs in three stages: mark, atomic and sweep. Mark and sweep are incremental and try to do a limited amount
 * of work every GC step; atomic is ran once per the GC cycle and is indivisible. In either case, the work happens during GC
 * steps that are "scheduled" by the GC pacing algorithm - the steps happen either from explicit calls to lua_gc, or after
 * the mutator (aka application) allocates some amount of memory, which is known as "GC assist". In either case, GC steps
 * can't happen concurrently with other access to VM state.
 *
 * Current GC stage is stored in global_State::gcstate, and has two additional stages for pause and second-phase mark, explained below.
 *
 * GC pacer is an algorithm that tries to ensure that GC can always catch up to the application allocating garbage, but do this
 * with minimal amount of effort. To configure the pacer Luau provides control over three variables: GC goal, defined as the
 * target heap size during atomic phase in relation to live heap size (e.g. 200% goal means the heap's worst case size is double
 * the total size of alive objects), step size (how many kilobytes should the application allocate for GC step to trigger), and
 * GC multiplier (how much should the GC try to mark relative to how much the application allocated). It's critical that step
 * multiplier is significantly above 1, as this is what allows the GC to catch up to the application's allocation rate, and
 * GC goal and GC multiplier are linked in subtle ways, described in lua.h comments for LUA_GCSETGOAL.
 *
 * During mark, GC tries to identify all reachable objects and mark them as reachable, while keeping unreachable objects unmarked.
 * During sweep, GC tries to sweep all objects that were not reachable at the end of mark. The atomic phase is needed to ensure
 * that all pending marking has completed and all objects that are still marked as unreachable are, in fact, unreachable.
 *
 * Notably, during mark GC doesn't free any objects, and so the heap size constantly grows; during sweep, GC doesn't do any marking
 * work, so it can't immediately free objects that became unreachable after sweeping started.
 *
 * Every collectable object has one of three colors at any given point in time: white, gray or black. This coloring scheme
 * is necessary to implement incremental marking: white objects have not been marked and may be unreachable, black objects
 * have been marked and will not be marked again if they stay black, and gray objects have been marked but may contain unmarked
 * references.
 *
 * Objects are allocated as white; however, during sweep, we need to differentiate between objects that remained white in the mark
 * phase (these are not reachable and can be freed) and objects that were allocated after the mark phase ended. Because of this, the
 * colors are encoded using three bits inside GCheader::marked: white0, white1 and black (so technically we use a four-color scheme:
 * any object can be white0, white1, gray or black). All bits are exclusive, and gray objects have all three bits unset. This allows
 * us to have the "current" white bit, which is flipped during atomic stage - during sweeping, objects that have the white color from
 * the previous mark may be deleted, and all other objects may or may not be reachable, and will be changed to the current white color,
 * so that the next mark can start coloring objects from scratch again.
 *
 * Crucially, the coloring scheme comes with what's known as a tri-color invariant: a black object may never point to a white object.
 *
 * At the end of atomic stage, the expectation is that there are no gray objects anymore, which means all objects are either black
 * (reachable) or white (unreachable = dead). Tri-color invariant is maintained throughout mark and atomic phase. To uphold this
 * invariant, every modification of an object needs to check if the object is black and the new referent is white; if so, we
 * need to either mark the referent, making it non-white (known as a forward barrier), or mark the object as gray and queue it
 * for additional marking (known as a backward barrier).
 *
 * Luau uses both types of barriers. Forward barriers advance GC progress, since they don't create new outstanding work for GC,
 * but they may be expensive when an object is modified many times in succession. Backward barriers are cheaper, as they defer
 * most of the work until "later", but they require queueing the object for a rescan which isn't always possible. Table writes usually
 * use backward barriers (but switch to forward barriers during second-phase mark), whereas upvalue writes and setmetatable use forward
 * barriers.
 *
 * Since marking is incremental, it needs a way to track progress, which is implemented as a gray set: at any point, objects that
 * are gray need to mark their white references, objects that are black have no pending work, and objects that are white have not yet
 * been reached. Once the gray set is empty, the work completes; as such, incremental marking is as simple as removing an object from
 * the gray set, and turning it to black (which requires turning all its white references to gray). The gray set is implemented as
 * an intrusive singly linked list, using `gclist` field in multiple objects (functions, tables, threads and protos). When an object
 * doesn't have gclist field, the marking of that object needs to be "immediate", changing the colors of all references in one go.
 *
 * When a black object is modified, it needs to become gray again. Objects like this are placed on a separate `grayagain` list by a
 * barrier - this is important because it allows us to have a mark stage that terminates when the gray set is empty even if the mutator
 * is constantly changing existing objects to gray. After mark stage finishes traversing `gray` list, we copy `grayagain` list to `gray`
 * once and incrementally mark it again. During this phase of marking, we may get more objects marked as `grayagain`, so after we finish
 * emptying out the `gray` list the second time, we finish the mark stage and do final marking of `grayagain` during atomic phase.
 * GC works correctly without this second-phase mark (called GCSpropagateagain), but it reduces the time spent during atomic phase.
 *
 * Sweeping is also incremental, but instead of working at a granularity of an object, it works at a granularity of a page: all GC
 * objects are allocated in special pages (see lmem.cpp for details), and sweeper traverses all objects in one page in one incremental
 * step, freeing objects that aren't reachable (old white), and recoloring all other objects with the new white to prepare them for next
 * mark. During sweeping we don't need to maintain the GC invariant, because our goal is to paint all objects with current white -
 * however, some barriers will still trigger (because some reachable objects are still black as sweeping didn't get to them yet), and
 * some barriers will proactively mark black objects as white to avoid extra barriers from triggering excessively.
 *
 * Most references that GC deals with are strong, and as such they fit neatly into the incremental marking scheme. Some, however, are
 * weak - notably, tables can be marked as having weak keys/values (using __mode metafield). During incremental marking, we don't know
 * for certain if a given object is alive - if it's marked as black, it definitely was reachable during marking, but if it's marked as
 * white, we don't know if it's actually unreachable. Because of this, we need to defer weak table handling to the atomic phase; after
 * all objects are marked, we traverse all weak tables (that are linked into special weak table lists using `gclist` during marking),
 * and remove all entries that have white keys or values. If keys or values are strong, they are marked normally.
 *
 * The simplified scheme described above isn't fully accurate because of threads and upvalues.
 *
 * Threads are hard to deal with because for them to fit into the white-gray-black scheme, writes to thread stacks need to have barriers
 * that turn the thread from black (already scanned) to gray - but this is very expensive because stack writes are very common. To
 * get around this problem, threads have an "active" state which means that a thread is actively executing code. When GC reaches an active
 * thread, it keeps it as gray, and rescans it during atomic phase. When a thread is inactive, GC instead paints the thread black. All
 * API calls that can write to thread stacks outside of execution (which implies active) uses a thread barrier that checks if the thread is
 * black, and if it is it marks it as gray and puts it on a gray list to be rescanned during atomic phase.
 *
 * Upvalues are special objects that can be closed, in which case they contain the value (acting as a reference cell) and can be dealt
 * with using the regular algorithm, or open, in which case they refer to a stack slot in some other thread. These are difficult to deal
 * with because the stack writes are not monitored. Because of this open upvalues are treated in a somewhat special way: they are never marked
 * as black (doing so would violate the GC invariant), and they are kept in a special global list (global_State::uvhead) which is traversed
 * during atomic phase. This is needed because an open upvalue might point to a stack location in a dead thread that never marked the stack
 * slot - upvalues like this are identified since they don't have `markedopen` bit set during thread traversal and closed in `clearupvals`.
 */

#define GC_SWEEPPAGESTEPCOST 16

#define GC_INTERRUPT(state) \
    { \
        void (*interrupt)(lua_State*, int) = g->cb.interrupt; \
        if (LUAU_UNLIKELY(!!interrupt)) \
            interrupt(L, state); \
    }

#define makewhite(g, x) ((x)->gch.marked = cast_byte(((x)->gch.marked & maskmarks) | luaC_white(g)))

#define white2gray(x) reset2bits((x)->gch.marked, WHITE0BIT, WHITE1BIT)
#define black2gray(x) resetbit((x)->gch.marked, BLACKBIT)

#define stringmark(s) (reset2bits((s)->marked, WHITE0BIT, WHITE1BIT), l_setbit((s)->marked, BLACKBIT))

#define markvalue(g, o) \
    { \
        checkconsistency(o); \
        if (iscollectable(o) && iswhite(gcvalue(o))) \
            reallymarkobject(g, gcvalue(o)); \
    }

#define markobject(g, t) \
    { \
        if (iswhite(obj2gco(t))) \
            reallymarkobject(g, obj2gco(t)); \
    }

#ifdef LUAI_GCMETRICS
static void recordGcStateStep(global_State* g, int startgcstate, double seconds, bool assist, size_t work)
{
    switch (startgcstate)
    {
    case GCSpause:
        // record root mark time if we have switched to next state
        if (g->gcstate == GCSpropagate)
        {
            g->gcmetrics.currcycle.marktime += seconds;

            if (assist)
                g->gcmetrics.currcycle.markassisttime += seconds;
        }
        break;
    case GCSpropagate:
    case GCSpropagateagain:
        g->gcmetrics.currcycle.marktime += seconds;
        g->gcmetrics.currcycle.markwork += work;

        if (assist)
            g->gcmetrics.currcycle.markassisttime += seconds;
        break;
    case GCSatomic:
        g->gcmetrics.currcycle.atomictime += seconds;
        break;
    case GCSsweep:
        g->gcmetrics.currcycle.sweeptime += seconds;
        g->gcmetrics.currcycle.sweepwork += work;

        if (assist)
            g->gcmetrics.currcycle.sweepassisttime += seconds;
        break;
    default:
        LUAU_ASSERT(!"Unexpected GC state");
    }

    if (assist)
    {
        g->gcmetrics.stepassisttimeacc += seconds;
        g->gcmetrics.currcycle.assistwork += work;
    }
    else
    {
        g->gcmetrics.stepexplicittimeacc += seconds;
        g->gcmetrics.currcycle.explicitwork += work;
    }
}

static double recordGcDeltaTime(double& timer)
{
    double now = lua_clock();
    double delta = now - timer;
    timer = now;
    return delta;
}

static void startGcCycleMetrics(global_State* g)
{
    g->gcmetrics.currcycle.starttimestamp = lua_clock();
    g->gcmetrics.currcycle.pausetime = g->gcmetrics.currcycle.starttimestamp - g->gcmetrics.lastcycle.endtimestamp;
}

static void finishGcCycleMetrics(global_State* g)
{
    g->gcmetrics.currcycle.endtimestamp = lua_clock();
    g->gcmetrics.currcycle.endtotalsizebytes = g->totalbytes;

    g->gcmetrics.completedcycles++;
    g->gcmetrics.lastcycle = g->gcmetrics.currcycle;
    g->gcmetrics.currcycle = GCCycleMetrics();

    g->gcmetrics.currcycle.starttotalsizebytes = g->totalbytes;
    g->gcmetrics.currcycle.heaptriggersizebytes = g->GCthreshold;
}
#endif

static void removeentry(LuaNode* n)
{
    LUAU_ASSERT(ttisnil(gval(n)));
    if (iscollectable(gkey(n)))
        setttype(gkey(n), LUA_TDEADKEY); // dead key; remove it
}

static void reallymarkobject(global_State* g, GCObject* o)
{
    LUAU_ASSERT(iswhite(o) && !isdead(g, o));
    white2gray(o);
    switch (o->gch.tt)
    {
    case LUA_TSTRING:
    {
        gray2black(o); // strings are never gray
        return;
    }
    case LUA_TUSERDATA:
    {
        if (FFlag::LuauGcTraceUdata)
        {
            gray2black(o); // udata are never gray
            Udata* u = gco2u(o);
            if (u->tag < LUA_UTAG_LIMIT)
                if (lua_UserdataMark markfn = g->udatamark[u->tag])
                    markfn(g->mainthread, u->data);
            if (LuaTable* mt = u->metatable)
                markobject(g, mt);
            return;
        }
        else
        {
            LuaTable* mt = gco2u(o)->metatable;
            gray2black(o); // udata are never gray
            if (mt)
                markobject(g, mt);
            return;
        }
    }
    case LUA_TUPVAL:
    {
        UpVal* uv = gco2uv(o);
        markvalue(g, uv->v);
        if (!upisopen(uv)) // closed?
            gray2black(o); // open upvalues are never black
        return;
    }
    case LUA_TFUNCTION:
    {
        gco2cl(o)->gclist = g->gray;
        g->gray = o;
        break;
    }
    case LUA_TTABLE:
    {
        gco2h(o)->gclist = g->gray;
        g->gray = o;
        break;
    }
    case LUA_TTHREAD:
    {
        gco2th(o)->gclist = g->gray;
        g->gray = o;
        break;
    }
    case LUA_TVECTOR:
    {
        gray2black(o); // vectors are never gray
        return;
    }
    case LUA_TBUFFER:
    {
        gray2black(o); // buffers are never gray
        return;
    }
    case LUA_TPROTO:
    {
        gco2p(o)->gclist = g->gray;
        g->gray = o;
        break;
    }
    case LUA_TCLASS:
    {
        gco2class(o)->gclist = g->gray;
        g->gray = o;
        break;
    }
    case LUA_TOBJECT:
    {
        gco2object(o)->gclist = g->gray;
        g->gray = o;
        break;
    }
    default:
        LUAU_ASSERT(0);
    }
}

static const char* gettablemode(global_State* g, LuaTable* h)
{
    const TValue* mode = gfasttm(g, h->metatable, TM_MODE);

    if (mode && ttisstring(mode))
        return svalue(mode);

    return NULL;
}

static int traversetable(global_State* g, LuaTable* h)
{
    int i;
    int weakkey = 0;
    int weakvalue = 0;
    if (h->metatable)
        markobject(g, cast_to(LuaTable*, h->metatable));

    // is there a weak mode?
    if (const char* modev = gettablemode(g, h))
    {
        weakkey = (strchr(modev, 'k') != NULL);
        weakvalue = (strchr(modev, 'v') != NULL);
        if (weakkey || weakvalue)
        {                         // is really weak?
            h->gclist = g->weak;  // must be cleared after GC, ...
            g->weak = obj2gco(h); // ... so put in the appropriate list
        }
    }

    if (weakkey && weakvalue)
        return 1;
    if (!weakvalue)
    {
        i = h->sizearray;
        while (i--)
            markvalue(g, &h->array[i]);
    }
    i = sizenode(h);
    while (i--)
    {
        LuaNode* n = gnode(h, i);
        LUAU_ASSERT(ttype(gkey(n)) != LUA_TDEADKEY || ttisnil(gval(n)));
        if (ttisnil(gval(n)))
            removeentry(n); // remove empty entries
        else
        {
            LUAU_ASSERT(!ttisnil(gkey(n)));
            if (!weakkey)
                markvalue(g, gkey(n));
            if (!weakvalue)
                markvalue(g, gval(n));
        }
    }
    return weakkey || weakvalue;
}

/*
** All marks are conditional because a GC may happen while the
** prototype is still being created
*/
static void traverseproto(global_State* g, Proto* f)
{
    int i;
    if (f->source)
        stringmark(f->source);
    if (f->debugname)
        stringmark(f->debugname);
    for (i = 0; i < f->sizek; i++) // mark literals
        markvalue(g, &f->k[i]);
    for (i = 0; i < f->sizeupvalues; i++)
    { // mark upvalue names
        if (f->upvalues[i])
            stringmark(f->upvalues[i]);
    }
    for (i = 0; i < f->sizep; i++)
    { // mark nested protos
        if (f->p[i])
            markobject(g, f->p[i]);
    }
    for (i = 0; i < f->sizelocvars; i++)
    { // mark local-variable names
        if (f->locvars[i].varname)
            stringmark(f->locvars[i].varname);
    }
    if (f->optimized)
        markobject(g, f->optimized);

    if (f->deoptimized)
        markobject(g, f->deoptimized);

    if (f->lazychunk)
    {
        markobject(g, f->lazychunk->envt);
        markobject(g, f->lazychunk->importenv);
    }

    // a lazy-load stub has no code to compile yet; it is examined once built
    if (FFlag::LuauRuntimeFeedback && g->ecb.examinefunction && !f->lazychunk)
    {
        if ((f->execflags & PEF_EXECLOCKED) == 0)
            g->ecb.examinefunction(g->mainthread, f);
    }
}

static void traverseclosure(global_State* g, Closure* cl)
{
    markobject(g, cl->env);
    if (cl->isC)
    {
        if (TString* str = cl->c.debugname)
            stringmark(str);

        int i;
        for (i = 0; i < cl->nupvalues; i++) // mark its upvalues
            markvalue(g, &cl->c.upvals[i]);
    }
    else
    {
        int i;
        LUAU_ASSERT(cl->nupvalues == cl->l.p->nups);
        markobject(g, cast_to(Proto*, cl->l.p));
        for (i = 0; i < cl->nupvalues; i++) // mark its upvalues
            markvalue(g, &cl->l.uprefs[i]);
    }
}

static void traversestack(global_State* g, lua_State* l)
{
    markobject(g, l->gt);
    if (l->sgt)
        markobject(g, l->sgt);

    if (l->namecall)
        stringmark(l->namecall);

    if (l->finalizers)
        markobject(g, l->finalizers);

    for (StkId o = l->stack; o < l->top; o++)
        markvalue(g, o);

    for (UpVal* uv = l->openupval; uv; uv = uv->u.open.threadnext)
    {
        LUAU_ASSERT(upisopen(uv));
        uv->markedopen = 1;
        markobject(g, uv);
    }
}

static void traverseclass(global_State* g, LuauClass* classobject)
{
    markobject(g, classobject->name);
    if (classobject->super)
        markobject(g, classobject->super);
    markobject(g, classobject->memberstooffset);
    for (uint32_t i = 0; i < luaR_offsettomemberlength(classobject); i++)
    {
        if (TString* str = classobject->offsettomember[i])
            markobject(g, str);
    }
    // Includes this class's private static members, which live at the tail of staticmembers.
    for (uint32_t i = 0; i < luaR_numstaticmembers(classobject); i++)
        markvalue(g, &classobject->staticmembers[i]);
    if (classobject->metatable)
        markobject(g, classobject->metatable);
    if (classobject->instancemetatable)
        markobject(g, classobject->instancemetatable);
}

static void traverseobject(global_State* g, LuauObject* classinst)
{
    markobject(g, classinst->lclass);
    for (uint32_t i = 0; i < classinst->numberofmembers; i++)
        markvalue(g, &classinst->members[i]);
}

static void clearstack(lua_State* l)
{
    StkId stack_end = l->stack + l->stacksize;
    for (StkId o = l->top; o < stack_end; o++) // clear not-marked stack slice
        setnilvalue(o);
}

static void shrinkstack(lua_State* L)
{
    // compute used stack - note that we can't use th->top if we're in the middle of vararg call
    StkId lim = L->top;
    for (CallInfo* ci = L->base_ci; ci <= L->ci; ci++)
    {
        LUAU_ASSERT(ci->top <= L->stack_last);
        if (lim < ci->top)
            lim = ci->top;
    }

    // shrink stack and callinfo arrays if we aren't using most of the space
    int ci_used = cast_int(L->ci - L->base_ci); // number of `ci' in use
    int s_used = cast_int(lim - L->stack);      // part of stack in use
    if (L->size_ci > LUAI_MAXCALLS)             // handling overflow?
        return;                                 // do not touch the stacks

    if (3 * size_t(ci_used) < size_t(L->size_ci) && 2 * BASIC_CI_SIZE < L->size_ci)
        luaD_reallocCI(L, L->size_ci / 2); // still big enough...
    condhardstacktests(luaD_reallocCI(L, ci_used + 1));

    if (3 * size_t(s_used) < size_t(L->stacksize) && 2 * (BASIC_STACK_SIZE + EXTRA_STACK) < L->stacksize)
        luaD_reallocstack(L, L->stacksize / 2, 0); // still big enough...
    condhardstacktests(luaD_reallocstack(L, s_used, 0));
}

static void shrinkstackprotected(lua_State* L)
{
    struct CallContext
    {
        static void run(lua_State* L, void* ud)
        {
            shrinkstack(L);
        }
    } ctx = {};

    // the resize call can fail on exception, in which case we will continue with original size
    int status = luaD_rawrunprotected(L, &CallContext::run, &ctx);
    LUAU_ASSERT(status == LUA_OK || status == LUA_ERRMEM);
}

/*
** traverse one gray object, turning it to black.
** Returns `quantity' traversed.
*/
static size_t propagatemark(global_State* g)
{
    GCObject* o = g->gray;
    LUAU_ASSERT(isgray(o));
    gray2black(o);
    switch (o->gch.tt)
    {
    case LUA_TTABLE:
    {
        LuaTable* h = gco2h(o);
        g->gray = h->gclist;
        if (traversetable(g, h)) // table is weak?
            black2gray(o);       // keep it gray

        return sizeof(LuaTable) + sizeof(TValue) * h->sizearray + sizeof(LuaNode) * (h->node == &luaH_dummynode ? 0 : sizenode(h));
    }
    case LUA_TFUNCTION:
    {
        Closure* cl = gco2cl(o);
        g->gray = cl->gclist;
        traverseclosure(g, cl);
        return cl->isC ? sizeCclosure(cl->nupvalues) : sizeLclosure(cl->nupvalues);
    }
    case LUA_TTHREAD:
    {
        lua_State* th = gco2th(o);
        g->gray = th->gclist;

        bool active = th->isactive || th == th->global->mainthread;

        traversestack(g, th);

        // active threads will need to be rescanned later to mark new stack writes so we mark them gray again
        if (active)
        {
            th->gclist = g->grayagain;
            g->grayagain = o;

            black2gray(o);
        }

        // the stack needs to be cleared after the last modification of the thread state before sweep begins
        // if the thread is inactive, we might not see the thread in this cycle so we must clear it now
        if (!active || g->gcstate == GCSatomic)
            clearstack(th);

        // we could shrink stack at any time but we opt to do it during initial mark to do that just once per cycle
        if (g->gcstate == GCSpropagate)
            shrinkstackprotected(th);

        return sizeof(lua_State) + sizeof(TValue) * th->stacksize + sizeof(CallInfo) * th->size_ci;
    }
    case LUA_TPROTO:
    {
        Proto* p = gco2p(o);
        g->gray = p->gclist;
        traverseproto(g, p);

        return sizeof(Proto) + sizeof(Instruction) * p->sizecode + sizeof(Proto*) * p->sizep + sizeof(TValue) * p->sizek + p->sizelineinfo +
               sizeof(LocVar) * p->sizelocvars + sizeof(TString*) * p->sizeupvalues + p->sizetypeinfo;
    }
    case LUA_TCLASS:
    {
        LuauClass* classobject = gco2class(o);
        g->gray = classobject->gclist;
        traverseclass(g, classobject);
        // We've traversed the "object" itself ...
        return sizeof(LuauClass) +
               // ... plus the method closures, each a `TValue` wide ...
               (luaR_numstaticmembers(classobject) * sizeof(TValue)) +
               // ... plus a string pointer for each method or property except for private static members, each a pointer wide.
               (luaR_offsettomemberlength(classobject) * sizeof(TString*));
    }
    case LUA_TOBJECT:
    {
        LuauObject* classinst = gco2object(o);
        g->gray = classinst->gclist;
        traverseobject(g, classinst);
        // We've traversed the instance and its instance fields
        return sizeof(LuauObject) + classinst->numberofmembers * sizeof(TValue);
    }
    default:
        LUAU_ASSERT(0);
        return 0;
    }
}

static void embeddermarkref(lua_State* L, int ref)
{
    LUAU_ASSERT(FFlag::LuauGcTraceUdata);
    if (ref <= LUA_REFNIL)
        return;
    LuaTable* wt = hvalue(&L->global->weakregistry);
    const TValue* slot = luaH_getnum(wt, ref);
    if (iscollectable(slot) && iswhite(gcvalue(slot)))
        reallymarkobject(L->global, gcvalue(slot));
}

static size_t propagateall(global_State* g)
{
    size_t work = 0;
    while (g->gray)
    {
        work += propagatemark(g);
    }
    return work;
}

/*
** The next function tells whether a key or value can be cleared from
** a weak table. Non-collectable objects are never removed from weak
** tables. Strings behave as `values', so are never removed too. for
** other objects: if really collected, cannot keep them.
*/
static int isobjcleared(GCObject* o)
{
    if (o->gch.tt == LUA_TSTRING)
    {
        stringmark(&o->ts); // strings are `values', so are never weak
        return 0;
    }

    return iswhite(o);
}

#define iscleared(o) (iscollectable(o) && isobjcleared(gcvalue(o)))

static void tableresizeprotected(lua_State* L, LuaTable* t, int nhsize)
{
    struct CallContext
    {
        LuaTable* t;
        int nhsize;

        static void run(lua_State* L, void* ud)
        {
            CallContext* ctx = (CallContext*)ud;

            luaH_resizehash(L, ctx->t, ctx->nhsize);
        }
    } ctx = {t, nhsize};

    // the resize call can fail on exception, in which case we will continue with original size
    int status = luaD_rawrunprotected(L, &CallContext::run, &ctx);
    LUAU_ASSERT(status == LUA_OK || status == LUA_ERRMEM);
}

static void rebuildmetacache(lua_State* L, LuaTable* h)
{
    uint8_t tmcache = 0;

    for (int event = 0; event < TM_N; ++event)
    {
        const TValue* value = luaH_getstr(h, L->global->tmname[event]);
        setobj(L, getmetacache(h, event), value);

        if (event <= TM_EQ && ttisnil(value))
            tmcache |= cast_byte(1u << event);
    }

    h->tmcache = tmcache;
}

/*
** clear collected entries from weaktables
*/
static size_t cleartable(lua_State* L, GCObject* l)
{
    size_t work = 0;
    while (l)
    {
        LuaTable* h = gco2h(l);

        work += sizeof(LuaTable) + sizeof(TValue) * h->sizearray + sizeof(LuaNode) * (h->node == &luaH_dummynode ? 0 : sizenode(h));

        int i = h->sizearray;
        while (i--)
        {
            TValue* o = &h->array[i];
            if (iscleared(o))   // value was collected?
                setnilvalue(o); // remove value
        }
        i = sizenode(h);
        int activevalues = 0;
        while (i--)
        {
            LuaNode* n = gnode(h, i);

            // non-empty entry?
            if (!ttisnil(gval(n)))
            {
                // can we clear key or value?
                if (iscleared(gkey(n)) || iscleared(gval(n)))
                {
                    setnilvalue(gval(n)); // remove value ...
                    removeentry(n);       // remove entry from table
                }
                else
                {
                    activevalues++;
                }
            }
        }

        if (hasmetacache(h))
            rebuildmetacache(L, h);

        if (!h->readonly) // frozen tables do not shrink
        {
            if (const char* modev = gettablemode(L->global, h))
            {
                // are we allowed to shrink this weak table?
                if (strchr(modev, 's'))
                {
                    // shrink at 37.5% occupancy
                    if (activevalues < sizenode(h) * 3 / 8)
                        tableresizeprotected(L, h, activevalues);
                }
            }
        }

        l = h->gclist;
    }
    return work;
}

static void freeobj(lua_State* L, GCObject* o, lua_Page* page)
{
    if (o->gch.marked & bitmask(HASHIDBIT))
        luaH_forgetid(o);
    if (o->gch.marked & bitmask(PROFBIT))
        luaP_freed(L, o);

    switch (o->gch.tt)
    {
    case LUA_TPROTO:
        luaF_freeproto(L, gco2p(o), page);
        break;
    case LUA_TFUNCTION:
        luaF_freeclosure(L, gco2cl(o), page);
        break;
    case LUA_TUPVAL:
        luaF_freeupval(L, gco2uv(o), page);
        break;
    case LUA_TTABLE:
        luaH_free(L, gco2h(o), page);
        break;
    case LUA_TTHREAD:
        LUAU_ASSERT(gco2th(o) != L && gco2th(o) != L->global->mainthread);
        luaE_freethread(L, gco2th(o), page);
        break;
    case LUA_TSTRING:
        luaS_free(L, gco2ts(o), page);
        break;
    case LUA_TUSERDATA:
        luaU_freeudata(L, gco2u(o), page);
        break;
    case LUA_TVECTOR:
        luaM_freevector(L, gco2vec(o), page);
        break;
    case LUA_TBUFFER:
        luaB_freebuffer(L, gco2buf(o), page);
        break;
    case LUA_TCLASS:
        luaR_freeclass(L, gco2class(o), page);
        break;
    case LUA_TOBJECT:
        luaR_freeobject(L, gco2object(o), page);
        break;
    default:
        LUAU_ASSERT(0);
    }
}

template<int Type>
static void freeobjtagged(lua_State* L, GCObject* o, lua_Page* page);

template<>
void freeobjtagged<LUA_TBUFFER>(lua_State* L, GCObject* o, lua_Page* page)
{
    if (o->gch.marked & bitmask(HASHIDBIT))
        luaH_forgetid(o);
    if (o->gch.marked & bitmask(PROFBIT))
        luaP_freed(L, o);
    luaB_freebuffer(L, gco2buf(o), page);
}

template<>
void freeobjtagged<-1>(lua_State* L, GCObject* o, lua_Page* page)
{
    freeobj(L, o, page);
}

static void stringresizeprotected(lua_State* L, int newsize)
{
    struct CallContext
    {
        int newsize;

        static void run(lua_State* L, void* ud)
        {
            CallContext* ctx = (CallContext*)ud;

            luaS_resize(L, ctx->newsize);
        }
    } ctx = {newsize};

    // the resize call can fail on exception, in which case we will continue with original size
    int status = luaD_rawrunprotected(L, &CallContext::run, &ctx);
    LUAU_ASSERT(status == LUA_OK || status == LUA_ERRMEM);
}

static void shrinkbuffers(lua_State* L)
{
    global_State* g = L->global;
    // check size of string hash
    if (g->strt.nuse < cast_to(uint32_t, g->strt.size / 4) && g->strt.size > LUA_MINSTRTABSIZE * 2)
        stringresizeprotected(L, g->strt.size / 2); // table is too big
}

static void shrinkbuffersfull(lua_State* L)
{
    global_State* g = L->global;
    // check size of string hash
    int hashsize = g->strt.size;
    while (g->strt.nuse < cast_to(uint32_t, hashsize / 4) && hashsize > LUA_MINSTRTABSIZE * 2)
        hashsize /= 2;
    if (hashsize != g->strt.size)
        stringresizeprotected(L, hashsize); // table is too big
}

static bool deletegco(void* context, lua_Page* page, GCObject* gco)
{
    lua_State* L = (lua_State*)context;
    freeobj(L, gco, page);
    return true;
}

void luaC_freeall(lua_State* L)
{
    global_State* g = L->global;

    LUAU_ASSERT(L == g->mainthread);

    luaM_visitgco(L, L, deletegco);

    for (int i = 0; i < g->strt.size; i++) // free all string lists
        LUAU_ASSERT(g->strt.hash[i] == NULL);

    LUAU_ASSERT(L->global->strt.nuse == 0);
}

static void markudatadirectaccess(global_State* g)
{
    for (int i = 0; i < UTAG_INTERNAL_LIMIT; i++)
    {
        lua_UdataDirectAccessData& udatadirect = g->udatadirect[i];

        markvalue(g, &udatadirect.indextm);
        markvalue(g, &udatadirect.newindextm);
        markvalue(g, &udatadirect.namecalltm);
    }
}

static void markudatadirectfields(global_State* g)
{
    for (int i = 0; i < UTAG_INTERNAL_LIMIT; i++)
        if (g->udatadirectfields[i])
            markobject(g, g->udatadirectfields[i]);
}

static void markmt(global_State* g)
{
    int i;
    for (i = 0; i < LUA_T_COUNT; i++)
        if (g->mt[i])
            markobject(g, g->mt[i]);
}

static void marktaggetmt(global_State* g)
{
    for (int i = 0; i < LUA_UTAG_LIMIT; i++)
    {
        if (g->udatamt[i])
            markobject(g, g->udatamt[i]);
    }
}

static void markfastpcalls(global_State* g)
{
    if (g->builtinPcall)
        markobject(g, g->builtinPcall);

    if (g->builtinXpcall)
        markobject(g, g->builtinXpcall);
}

// mark root set
static void markroot(lua_State* L)
{
    global_State* g = L->global;
    g->gray = NULL;
    g->grayagain = NULL;
    g->weak = NULL;
    markobject(g, g->mainthread);
    // make global table be traversed before main stack
    markobject(g, g->mainthread->gt);
    markvalue(g, registry(L));
    if (FFlag::LuauGcTraceUdata)
    {
        markvalue(g, &g->weakregistry);
        if (g->embeddergc)
            g->embeddergc(g->mainthread, nullptr);
    }

    markudatadirectaccess(g);

    markudatadirectfields(g);

    markfastpcalls(g);

    markmt(g);

    marktaggetmt(g);

    // (a host's typeof names: lua_settypeofnames)
    if (g->typeofnames)
        markobject(g, g->typeofnames);
    if (g->vectortypename)
        markobject(g, g->vectortypename);
    g->gcstate = GCSpropagate;
}

static size_t remarkupvals(global_State* g)
{
    size_t work = 0;

    for (UpVal* uv = g->uvhead.u.open.next; uv != &g->uvhead; uv = uv->u.open.next)
    {
        work += sizeof(UpVal);

        LUAU_ASSERT(upisopen(uv));
        LUAU_ASSERT(uv->u.open.next->u.open.prev == uv && uv->u.open.prev->u.open.next == uv);
        LUAU_ASSERT(!isblack(obj2gco(uv))); // open upvalues are never black

        if (isgray(obj2gco(uv)))
            markvalue(g, uv->v);
    }

    return work;
}

static size_t clearupvals(lua_State* L)
{
    global_State* g = L->global;

    size_t work = 0;

    for (UpVal* uv = g->uvhead.u.open.next; uv != &g->uvhead;)
    {
        work += sizeof(UpVal);

        LUAU_ASSERT(upisopen(uv));
        LUAU_ASSERT(uv->u.open.next->u.open.prev == uv && uv->u.open.prev->u.open.next == uv);
        LUAU_ASSERT(!isblack(obj2gco(uv))); // open upvalues are never black
        LUAU_ASSERT(iswhite(obj2gco(uv)) || !iscollectable(uv->v) || !iswhite(gcvalue(uv->v)));

        if (uv->markedopen)
        {
            // upvalue is still open (belongs to alive thread)
            LUAU_ASSERT(isgray(obj2gco(uv)));
            uv->markedopen = 0; // for next cycle
            uv = uv->u.open.next;
        }
        else
        {
            // upvalue is either dead, or alive but the thread is dead; unlink and close
            UpVal* next = uv->u.open.next;
            luaF_closeupval(L, uv, /* dead= */ iswhite(obj2gco(uv)));
            uv = next;
        }
    }

    return work;
}

static size_t atomic(lua_State* L)
{
    global_State* g = L->global;
    LUAU_ASSERT(g->gcstate == GCSatomic);

    size_t work = 0;

#ifdef LUAI_GCMETRICS
    double currts = lua_clock();
#endif

    // remark occasional upvalues of (maybe) dead threads
    work += remarkupvals(g);
    // traverse objects caught by write barrier and by 'remarkupvals'
    work += propagateall(g);

#ifdef LUAI_GCMETRICS
    g->gcmetrics.currcycle.atomictimeupval += recordGcDeltaTime(currts);
#endif

    // remark weak tables
    g->gray = g->weak;
    g->weak = NULL;
    LUAU_ASSERT(!iswhite(obj2gco(g->mainthread)));

    markobject(g, L); // mark running thread
    markmt(g);        // mark basic metatables (again)

    marktaggetmt(g); // mark tagged userdata metatables (again)

    markudatadirectaccess(g); // mark tagged userdata direct access functions (again)

    markudatadirectfields(g); // mark direct field dispatch tables (again)

    markfastpcalls(g);

    work += propagateall(g);

#ifdef LUAI_GCMETRICS
    g->gcmetrics.currcycle.atomictimeweak += recordGcDeltaTime(currts);
#endif

    // remark gray again
    g->gray = g->grayagain;
    g->grayagain = NULL;
    work += propagateall(g);

#ifdef LUAI_GCMETRICS
    g->gcmetrics.currcycle.atomictimegray += recordGcDeltaTime(currts);
#endif

    // fixed-point algorithm for embedder references
    if (FFlag::LuauGcTraceUdata && g->embeddergc)
    {
        while (g->embeddergc(g->mainthread, embeddermarkref) != 0)
        {
            work += propagateall(g);
        }
    }

#ifdef LUAI_GCMETRICS
    if (FFlag::LuauGcTraceUdata)
        g->gcmetrics.currcycle.atomictimeembedder += recordGcDeltaTime(currts);
#endif

    // remove collected objects from weak tables
    work += cleartable(L, g->weak);
    g->weak = NULL;

#ifdef LUAI_GCMETRICS
    g->gcmetrics.currcycle.atomictimeclear += recordGcDeltaTime(currts);
#endif

    // close orphaned live upvalues of dead threads and clear dead upvalues
    work += clearupvals(L);

#ifdef LUAI_GCMETRICS
    g->gcmetrics.currcycle.atomictimeupval += recordGcDeltaTime(currts);
#endif

    // flip current white
    g->currentwhite = cast_byte(otherwhite(g));
    g->sweepgcopage = g->allgcopages;
    g->sweepgcopage_cage = g->allgcopages_cage;

    g->sweeppageset = 0;

    for (int i = 0; i < TAGGED_PAGESET_SIZE; i++)
        g->taggedpageset[i].sweeppage = g->taggedpageset[i].allpages;

    g->gcstate = GCSsweep;

    return work;
}

// a version of generic luaM_visitpage specialized for the main sweep stage
template<int Type = -1>
static int sweepgcopage(lua_State* L, lua_Page* page)
{
    char* start;
    char* end;
    int busyBlocks;
    int blockSize;
    luaM_getpagewalkinfo(page, &start, &end, &busyBlocks, &blockSize);

    LUAU_ASSERT(busyBlocks > 0);

    global_State* g = L->global;

    int deadmask = otherwhite(g);
    LUAU_ASSERT(testbit(deadmask, FIXEDBIT)); // make sure we never sweep fixed objects

    int newwhite = luaC_white(g);

    for (char* pos = start; pos != end; pos += blockSize)
    {
        GCObject* gco = (GCObject*)pos;

        // skip memory blocks that are already freed
        if (gco->gch.tt == LUA_TNIL)
            continue;

        // is the object alive?
        if ((gco->gch.marked ^ WHITEBITS) & deadmask)
        {
            LUAU_ASSERT(!isdead(g, gco));
            // make it white (for next cycle)
            gco->gch.marked = cast_byte((gco->gch.marked & maskmarks) | newwhite);
        }
        else
        {
            LUAU_ASSERT(isdead(g, gco));

            if (Type == -1)
                freeobj(L, gco, page);
            else
                freeobjtagged<Type>(L, gco, page);

            // if the last block was removed, page would be removed as well
            if (--busyBlocks == 0)
                return int(pos - start) / blockSize + 1;
        }
    }

    return int(end - start) / blockSize;
}

static size_t sweeppageset(lua_State* L, lua_Page*& pageset, size_t cost, size_t limit, int type)
{
    while (pageset && cost < limit)
    {
        lua_Page* next = luaM_getnextpage(pageset); // page sweep might destroy the page

        int steps = 0;

        switch (type)
        {
        case -1:
            steps = sweepgcopage<-1>(L, pageset);
            break;
        case LUA_TBUFFER:
            steps = sweepgcopage<LUA_TBUFFER>(L, pageset);
            break;
        case LUA_TVECTOR:
            steps = luaM_sweepvectorpage(L, pageset, otherwhite(L->global), luaC_white(L->global));
            break;
        default:
            LUAU_ASSERT(!"unexpected sweep pageset type");
            break;
        }

        pageset = next;
        cost += static_cast<size_t>(steps * GC_SWEEPPAGESTEPCOST);
    }

    return cost;
}

// the collector's clock: the host's (lua_setgcclock) when it gave one, else the wall clock
static double gcclock(global_State* g)
{
    return g->gcclock ? g->gcclock(g->gcclockud) : lua_clock();
}

static size_t gcstep(lua_State* L, size_t limit)
{
    size_t cost = 0;
    global_State* g = L->global;
    switch (g->gcstate)
    {
    case GCSpause:
    {
        markroot(L); // start a new collection
        LUAU_ASSERT(g->gcstate == GCSpropagate);
        break;
    }
    case GCSpropagate:
    {
        while (g->gray && cost < limit)
        {
            cost += propagatemark(g);
        }

        if (!g->gray)
        {
#ifdef LUAI_GCMETRICS
            g->gcmetrics.currcycle.propagatework = g->gcmetrics.currcycle.explicitwork + g->gcmetrics.currcycle.assistwork;
#endif

            // perform one iteration over 'gray again' list
            g->gray = g->grayagain;
            g->grayagain = NULL;

            g->gcstate = GCSpropagateagain;
        }
        break;
    }
    case GCSpropagateagain:
    {
        while (g->gray && cost < limit)
        {
            cost += propagatemark(g);
        }

        if (!g->gray) // no more `gray' objects
        {
#ifdef LUAI_GCMETRICS
            g->gcmetrics.currcycle.propagateagainwork =
                g->gcmetrics.currcycle.explicitwork + g->gcmetrics.currcycle.assistwork - g->gcmetrics.currcycle.propagatework;
#endif

            g->gcstate = GCSatomic;
        }
        break;
    }
    case GCSatomic:
    {
#ifdef LUAI_GCMETRICS
        g->gcmetrics.currcycle.atomicstarttimestamp = lua_clock();
        g->gcmetrics.currcycle.atomicstarttotalsizebytes = g->totalbytes;
#endif

        g->gcstats.atomicstarttimestamp = gcclock(g);
        g->gcstats.atomicstarttotalsizebytes = g->totalbytes;

        cost = atomic(L); // finish mark phase

        LUAU_ASSERT(g->gcstate == GCSsweep);
        break;
    }
    case GCSsweep:
    {
        bool done = false;

        while (cost < limit && !done)
        {
            if (g->sweepgcopage)
                cost = sweeppageset(L, g->sweepgcopage, cost, limit, -1);
            else if (g->sweepgcopage_cage)
                cost = sweeppageset(L, g->sweepgcopage_cage, cost, limit, -1);
            else if (g->sweeppageset < TAGGED_PAGESET_SIZE && g->taggedpageset[g->sweeppageset].sweeppage)
                cost = sweeppageset(L, g->taggedpageset[g->sweeppageset].sweeppage, cost, limit, g->sweeppageset + TAGGED_PAGESET_BASE);
            else if (g->sweeppageset < TAGGED_PAGESET_SIZE)
                g->sweeppageset++;
            else
                done = true;
        }

        // nothing more to sweep?
        if (done)
        {
            // don't forget to visit main thread, it's the only object not allocated in GCO pages
            LUAU_ASSERT(!isdead(g, obj2gco(g->mainthread)));
            makewhite(g, obj2gco(g->mainthread)); // make it white (for next cycle)

            shrinkbuffers(L);

            g->gcstate = GCSpause; // end collection

            if (FFlag::LuauRuntimeFeedback && g->ecb.commitfunctions)
                g->ecb.commitfunctions(g->mainthread);
        }
        break;
    }
    default:
        LUAU_ASSERT(!"Unexpected GC state");
    }
    return cost;
}

static int64_t getheaptriggererroroffset(global_State* g)
{
    // adjust for error using Proportional-Integral controller
    // https://en.wikipedia.org/wiki/PID_controller
    int32_t errorKb = int32_t((g->gcstats.atomicstarttotalsizebytes - g->gcstats.heapgoalsizebytes) / 1024);

    // we use sliding window for the error integral to avoid error sum 'windup' when the desired target cannot be reached
    const size_t triggertermcount = sizeof(g->gcstats.triggerterms) / sizeof(g->gcstats.triggerterms[0]);

    int32_t* slot = &g->gcstats.triggerterms[g->gcstats.triggertermpos % triggertermcount];
    int32_t prev = *slot;
    *slot = errorKb;
    g->gcstats.triggerintegral += errorKb - prev;
    g->gcstats.triggertermpos++;

    // controller tuning
    // https://en.wikipedia.org/wiki/Ziegler%E2%80%93Nichols_method
    const double Ku = 0.9; // ultimate gain (measured)
    const double Tu = 2.5; // oscillation period (measured)

    const double Kp = 0.45 * Ku; // proportional gain
    const double Ti = 0.8 * Tu;
    const double Ki = 0.54 * Ku / Ti; // integral gain

    double proportionalTerm = Kp * errorKb;
    double integralTerm = Ki * g->gcstats.triggerintegral;

    double totalTerm = proportionalTerm + integralTerm;

    return int64_t(totalTerm * 1024);
}

// the heap can shrink between measurements (after a full collection, or when thread stacks are shrunk during marking), which counts as no growth
static size_t getheapgrowth(size_t current, size_t previous)
{
    return current > previous ? current - previous : 0;
}

static size_t getheaptrigger(global_State* g, size_t heapgoal)
{
    // adjust threshold based on a guess of how many bytes will be allocated between the cycle start and sweep phase
    // our goal is to begin the sweep when used memory has reached the heap goal
    const double durationthreshold = 1e-3;
    double allocationduration = g->gcstats.atomicstarttimestamp - g->gcstats.endtimestamp;

    // avoid measuring intervals smaller than 1ms
    if (allocationduration < durationthreshold)
        return heapgoal;

    double allocationrate;
    if (DFFlag::LuauGcHeapShrinkFix)
        allocationrate = getheapgrowth(g->gcstats.atomicstarttotalsizebytes, g->gcstats.endtotalsizebytes) / allocationduration;
    else
        allocationrate = (g->gcstats.atomicstarttotalsizebytes - g->gcstats.endtotalsizebytes) / allocationduration;
    double markduration = g->gcstats.atomicstarttimestamp - g->gcstats.starttimestamp;

    int64_t expectedgrowth = int64_t(markduration * allocationrate);
    int64_t offset = getheaptriggererroroffset(g);
    int64_t heaptrigger = heapgoal - (expectedgrowth + offset);

    // clamp the trigger between memory use at the end of the cycle and the heap goal
    return heaptrigger < int64_t(g->totalbytes) ? g->totalbytes : (heaptrigger > int64_t(heapgoal) ? heapgoal : size_t(heaptrigger));
}

size_t luaC_step(lua_State* L, bool assist)
{
    global_State* g = L->global;

    if (g->gcdisabled != 0)
        return 0;

    size_t lim = g->gcstepsize * g->gcstepmul / 100; // how much to work
    LUAU_ASSERT(g->totalbytes >= g->GCthreshold);
    size_t debt = g->totalbytes - g->GCthreshold;

    GC_INTERRUPT(0);

    // at the start of the new cycle
    if (g->gcstate == GCSpause)
        g->gcstats.starttimestamp = gcclock(g);

#ifdef LUAI_GCMETRICS
    if (g->gcstate == GCSpause)
        startGcCycleMetrics(g);

    double lasttimestamp = lua_clock();
#endif

    // if allocations outpace the GC to require an assist, adjust step size to cover the difference
    if (assist)
    {
        size_t need = debt * g->gcstepmul / 100;

        if (need > lim)
            lim = need;
    }

    int lastgcstate = g->gcstate;

    size_t work = gcstep(L, lim);

#ifdef LUAI_GCMETRICS
    recordGcStateStep(g, lastgcstate, lua_clock() - lasttimestamp, assist, work);
#endif

    size_t actualstepsize = work * 100 / g->gcstepmul;

    // at the end of the last cycle
    if (g->gcstate == GCSpause)
    {
        // at the end of a collection cycle, set goal based on gcgoal setting
        size_t heapgoal = (g->totalbytes / 100) * g->gcgoal;
        size_t heaptrigger = getheaptrigger(g, heapgoal);

        g->GCthreshold = heaptrigger;

        g->gcstats.heapgoalsizebytes = heapgoal;
        g->gcstats.endtimestamp = gcclock(g);
        g->gcstats.endtotalsizebytes = g->totalbytes;

#ifdef LUAI_GCMETRICS
        finishGcCycleMetrics(g);
#endif
    }
    else
    {
        g->GCthreshold = g->totalbytes + actualstepsize;

        // compensate if GC is "behind schedule" (has some debt to pay)
        if (g->GCthreshold >= debt)
            g->GCthreshold -= debt;
    }

    GC_INTERRUPT(lastgcstate);

    return actualstepsize;
}

void luaC_fullgc(lua_State* L)
{
    global_State* g = L->global;

#ifdef LUAI_GCMETRICS
    if (g->gcstate == GCSpause)
        startGcCycleMetrics(g);
#endif

    if (keepinvariant(g))
    {
        // reset sweep marks to sweep all elements (returning them to white)
        g->sweepgcopage = g->allgcopages;
        g->sweepgcopage_cage = g->allgcopages_cage;

        g->sweeppageset = 0;

        for (int i = 0; i < TAGGED_PAGESET_SIZE; i++)
            g->taggedpageset[i].sweeppage = g->taggedpageset[i].allpages;

        // reset other collector lists
        g->gray = NULL;
        g->grayagain = NULL;
        g->weak = NULL;
        g->gcstate = GCSsweep;
    }
    LUAU_ASSERT(g->gcstate == GCSpause || g->gcstate == GCSsweep);
    // finish any pending sweep phase
    while (g->gcstate != GCSpause)
    {
        LUAU_ASSERT(g->gcstate == GCSsweep);
        gcstep(L, SIZE_MAX);
    }

    // clear markedopen bits for all open upvalues; these might be stuck from half-finished mark prior to full gc
    for (UpVal* uv = g->uvhead.u.open.next; uv != &g->uvhead; uv = uv->u.open.next)
    {
        LUAU_ASSERT(upisopen(uv));
        uv->markedopen = 0;
    }

#ifdef LUAI_GCMETRICS
    finishGcCycleMetrics(g);
    startGcCycleMetrics(g);
#endif

    // run a full collection cycle
    markroot(L);
    while (g->gcstate != GCSpause)
    {
        gcstep(L, SIZE_MAX);
    }
    // reclaim as much buffer memory as possible (shrinkbuffers() called during sweep is incremental)
    shrinkbuffersfull(L);

    size_t heapgoalsizebytes = (g->totalbytes / 100) * g->gcgoal;

    // trigger cannot be correctly adjusted after a forced full GC.
    // we will try to place it so that we can reach the goal based on
    // the rate at which we run the GC relative to allocation rate
    // and on amount of bytes we need to traverse in propagation stage.
    // goal and stepmul are defined in percents
    g->GCthreshold = g->totalbytes * (g->gcgoal * g->gcstepmul / 100 - 100) / g->gcstepmul;

    // but it might be impossible to satisfy that directly
    if (g->GCthreshold < g->totalbytes)
        g->GCthreshold = g->totalbytes;

    g->gcstats.heapgoalsizebytes = heapgoalsizebytes;

    if (DFFlag::LuauGcHeapShrinkFix)
    {
        // full collection ends a cycle, so the heap growth is measured from this point
        g->gcstats.endtimestamp = gcclock(g);
        g->gcstats.endtotalsizebytes = g->totalbytes;
    }

#ifdef LUAI_GCMETRICS
    finishGcCycleMetrics(g);
#endif
}

void luaC_barrierf(lua_State* L, GCObject* o, GCObject* v)
{
    global_State* g = L->global;
    LUAU_ASSERT(isblack(o) && iswhite(v) && !isdead(g, v) && !isdead(g, o));
    LUAU_ASSERT(g->gcstate != GCSpause);
    // must keep invariant?
    if (keepinvariant(g))
        reallymarkobject(g, v); // restore invariant
    else                        // don't mind
        makewhite(g, o);        // mark as white just to avoid other barriers
}

void luaC_barriertable(lua_State* L, LuaTable* t, GCObject* v)
{
    global_State* g = L->global;
    GCObject* o = obj2gco(t);

    // in the second propagation stage, table assignment barrier works as a forward barrier
    if (g->gcstate == GCSpropagateagain)
    {
        LUAU_ASSERT(isblack(o) && iswhite(v) && !isdead(g, v) && !isdead(g, o));
        reallymarkobject(g, v);
        return;
    }

    LUAU_ASSERT(isblack(o) && !isdead(g, o));
    LUAU_ASSERT(g->gcstate != GCSpause);
    black2gray(o); // make table gray (again)
    t->gclist = g->grayagain;
    g->grayagain = o;
}

void luaC_barrierback(lua_State* L, GCObject* o, GCObject** gclist)
{
    global_State* g = L->global;
    LUAU_ASSERT(isblack(o) && !isdead(g, o));
    LUAU_ASSERT(g->gcstate != GCSpause);

    black2gray(o); // make object gray (again)
    *gclist = g->grayagain;
    g->grayagain = o;
}

void luaC_upvalclosed(lua_State* L, UpVal* uv)
{
    global_State* g = L->global;
    GCObject* o = obj2gco(uv);

    LUAU_ASSERT(!upisopen(uv)); // upvalue was closed but needs GC state fixup

    if (isgray(o))
    {
        if (keepinvariant(g))
        {
            gray2black(o); // closed upvalues need barrier
            luaC_barrier(L, uv, uv->v);
        }
        else
        { // sweep phase: sweep it (turning it into white)
            makewhite(g, o);
            LUAU_ASSERT(g->gcstate != GCSpause);
        }
    }
}

// measure the allocation rate in bytes/sec
// returns -1 if allocation rate cannot be measured
int64_t luaC_allocationrate(lua_State* L)
{
    global_State* g = L->global;
    const double durationthreshold = 1e-3; // avoid measuring intervals smaller than 1ms

    if (g->gcstate <= GCSatomic)
    {
        double duration = gcclock(g) - g->gcstats.endtimestamp;

        if (duration < durationthreshold)
            return -1;

        if (DFFlag::LuauGcHeapShrinkFix)
            return int64_t(getheapgrowth(g->totalbytes, g->gcstats.endtotalsizebytes) / duration);

        return int64_t((g->totalbytes - g->gcstats.endtotalsizebytes) / duration);
    }

    // totalbytes is unstable during the sweep, use the rate measured at the end of mark phase
    double duration = g->gcstats.atomicstarttimestamp - g->gcstats.endtimestamp;

    if (duration < durationthreshold)
        return -1;

    if (DFFlag::LuauGcHeapShrinkFix)
        return int64_t(getheapgrowth(g->gcstats.atomicstarttotalsizebytes, g->gcstats.endtotalsizebytes) / duration);

    return int64_t((g->gcstats.atomicstarttotalsizebytes - g->gcstats.endtotalsizebytes) / duration);
}

const char* luaC_statename(int state)
{
    switch (state)
    {
    case GCSpause:
        return "pause";

    case GCSpropagate:
        return "mark";

    case GCSpropagateagain:
        return "remark";

    case GCSatomic:
        return "atomic";

    case GCSsweep:
        return "sweep";

    default:
        return NULL;
    }
}

/*
** Cold touches (lua_coldtracking). A client runs a frame's engine work (layout, rendering, physics) between two frames' scripts, so a
** table, Luau closure or function a frame's script work touches first is out of the CPU's caches: once a frame over many such objects
** costs a client several cache misses each, which a hot loop never pays. The first touch in a frame marks the object (COLDBIT, a bit of
** its header no other use has) and, if the object was made before the frame began and the work is a script's, counts it; lua_coldframe
** clears the marks of every object marked since the last one. The marked objects' list and the state live outside the VM's heap, so the
** heap's size, the collector's pace and every value a script reads stay the same. A collected object's page goes back to the allocator
** only after the marks are cleared (luaC_colddefer), so the list never points into freed memory.
*/
static const uint16_t kColdOverflowSlot = 0xffffu;

struct ColdCode
{
    std::vector<int> ran;
    std::vector<uint32_t> ranBlocks;
    uint8_t* nativeColdBlocks = nullptr;
    uint32_t nativeColdBlockCount = 0;
    size_t active = SIZE_MAX;
};

struct ColdProtoSlot
{
    Proto* proto = nullptr;
    std::vector<int> ran;
    std::vector<uint32_t> ranBlocks;
    uint8_t* nativeColdBlocks = nullptr;
    uint32_t nativeColdBlockCount = 0;
    size_t active = SIZE_MAX;
    uint32_t lastframe = 0;
    bool blockopsTried = false;
    WorkBlockTable* blockops = nullptr;
};

struct NativeColdBlocks
{
    uint8_t* blocks = nullptr;
    uint32_t count = 0;
};

struct ColdState
{
    GCObject** touched = nullptr;
    size_t touchedcount = 0;
    size_t touchedcapacity = 0;
    lua_Page** pages = nullptr;
    size_t pagecount = 0;
    size_t pagecapacity = 0;
    // the kept pages' bytes (coldtrim gives them back once they pass coldtrimbytes)
    size_t pagebytes = 0;
    // the frames lua_coldframe began, and the last of them each function's code ran in (LUA_WORK_RAREPROTOS)
    uint32_t frame = 0;
    // direct-indexed slots keyed by 1-based Proto::coldslot (1..65534); avoids per-instruction hash lookups
    std::vector<ColdProtoSlot> slots;
    std::vector<uint16_t> freeslots;
    std::vector<uint16_t> activeSlots;
    // rare fallbacks: protos touched before coldprepare (lazy stubs / toggle-off), or >65534 live armed protos
    std::unordered_map<const void*, uint32_t>* protolast = nullptr;
    std::unordered_map<Proto*, ColdCode>* overflow = nullptr;
    std::vector<Proto*> activeOverflow;
};

// the states that track cold touches, by global_State::coldslot (0: none); slots are taken and given back under the lock, and each
// state reads only its own slot
static const unsigned int kColdSlots = 4096;
static ColdState* coldstates[kColdSlots];
static std::unordered_map<Proto*, NativeColdBlocks> nativeColdRegistry;
static std::mutex coldlock;

static bool lookupNativeColdBlocks(Proto* p, uint8_t** outBlocks, uint32_t* outCount)
{
    std::lock_guard<std::mutex> guard(coldlock);
    auto it = nativeColdRegistry.find(p);
    if (it == nativeColdRegistry.end())
        return false;
    *outBlocks = it->second.blocks;
    *outCount = it->second.count;
    return true;
}

// coldon and coldslot sit in padding: the state's size (counted in totalbytes) is the stock one, whatever the release's layout
#define LUAI_COLDALIGNUP(x, a) (((x) + (a) - 1) / (a) * (a))
#if UINTPTR_MAX > 0xffffffffu
static_assert(offsetof(global_State, coldon) == offsetof(global_State, gcdisabled) + 1 &&
                  offsetof(global_State, gray) == LUAI_COLDALIGNUP(offsetof(global_State, gcdisabled) + 1, alignof(GCObject*)),
    "coldon must sit in the padding before gray");
static_assert(offsetof(global_State, coldslot) == offsetof(global_State, gcstepsize) + sizeof(int) &&
                  offsetof(global_State, freepages) == LUAI_COLDALIGNUP(offsetof(global_State, gcstepsize) + sizeof(int), alignof(lua_Page*)),
    "coldslot must sit in the padding before freepages");
// Cold code's marker also uses padding: the prototype keeps its size, counted in the heap.
static_assert(offsetof(Proto, coldslot) == offsetof(Proto, execflags) + 2 &&
                  offsetof(Proto, lineinfo) == LUAI_COLDALIGNUP(offsetof(Proto, execflags) + 1, alignof(uint8_t*)),
    "Proto::coldslot must sit in the padding after execflags");
#endif
#undef LUAI_COLDALIGNUP

static bool coldgrow(void** items, size_t* capacity, size_t itemsize)
{
    size_t wanted = *capacity ? *capacity * 2 : 4096;
    void* grown = realloc(*items, wanted * itemsize);
    if (!grown)
        return false;
    *items = grown;
    *capacity = wanted;
    return true;
}

static void coldtrim(lua_State* L, ColdState* c);

// a full list of at least this many entries is trimmed (coldtrim) before it grows, and grows only if it is still over half full: a
// frame that makes objects without end (a loop that never yields) keeps a list of about twice its marked objects, trimmed after as
// many pushes as it kept
static const size_t kColdTrimEntries = size_t(1) << 20;

static void coldpush(lua_State* L, GCObject* o)
{
    global_State* g = L->global;
    ColdState* c = coldstates[g->coldslot];
    if (c->touchedcount == c->touchedcapacity)
    {
        bool trimmed = c->touchedcapacity >= kColdTrimEntries;
        if (trimmed)
            coldtrim(L, c);
        if ((!trimmed || c->touchedcount * 2 > c->touchedcapacity) && !coldgrow((void**)&c->touched, &c->touchedcapacity, sizeof(GCObject*)) &&
            c->touchedcount == c->touchedcapacity)
        {
            // (out of memory: stop tracking; the marks already set stay, so those objects read touched from now on)
            g->coldon = 0;
            return;
        }
    }
    c->touched[c->touchedcount++] = o;
}

// a function whose code runs first in this frame and did not run in the frame before: a client finds its code out of every cache
// (LUA_WORK_RAREPROTOS); the stamps live outside the VM's heap
static void coldrecent(global_State* g, GCObject* o, bool charge = true)
{
    ColdState* c = coldstates[g->coldslot];
    Proto* p = gco2p(o);
    uint16_t slot = p->coldslot;
    if (slot != 0 && slot != kColdOverflowSlot)
    {
        uint32_t& last = c->slots[slot - 1].lastframe;
        if (charge && (last == 0 || last + 1 < c->frame))
        {
            g->work.hostops[LUA_WORK_RAREPROTOS]++;
            luaE_workmarkhostop(g, LUA_WORK_RAREPROTOS);
        }
        last = c->frame;
        return;
    }
    if (!c->protolast)
        c->protolast = new (std::nothrow) std::unordered_map<const void*, uint32_t>();
    if (!c->protolast)
        return;
    uint32_t& last = (*c->protolast)[o];
    if (charge && (last == 0 || last + 1 < c->frame))
    {
        g->work.hostops[LUA_WORK_RAREPROTOS]++;
        luaE_workmarkhostop(g, LUA_WORK_RAREPROTOS);
    }
    last = c->frame;
}

// Code is armed once, and only the instructions that actually execute are rearmed at
// frame boundaries. No execution cursor belongs to a coroutine or to a call frame.
static void coldunarm(Proto* p)
{
    for (int pc = 0; pc < p->sizecode;)
    {
        int op = LUAU_INSN_OP(p->code[pc]);
        p->code[pc] &= ~Instruction(LUAU_INSN_COLD);
        pc += Luau::getOpLength(LuauOpcode(op));
    }
}

void luaC_coldprepare(lua_State* L, Proto* p)
{
    if (!L->global->coldon)
        return;
    // A lazy-load stub's code is one static instruction every stub shares (luau_loadlazy):
    // nothing to arm until the function is built, from its next frame on.
    if (p->lazychunk)
        return;
    // The host marks engine chunks after loading them. Revoke their markers too,
    // so code whose operation the host prices does not trap once per frame.
    if (p->flags & LUAU_PROTO_WORK_EXEMPT)
    {
        if (p->coldslot)
        {
            coldunarm(p);
            luaC_coldfreed(L, p);
        }
        return;
    }
    if (p->coldslot)
        return;
    ColdState* c = coldstates[L->global->coldslot];
    uint32_t prevLast = 0;
    if (c->protolast)
    {
        auto it = c->protolast->find(p);
        if (it != c->protolast->end())
        {
            prevLast = it->second;
            c->protolast->erase(it);
        }
    }
    uint16_t slotId;
    if (!c->freeslots.empty())
    {
        slotId = c->freeslots.back();
        c->freeslots.pop_back();
        ColdProtoSlot& s = c->slots[slotId - 1];
        s.proto = p;
        s.ran.clear();
        s.ranBlocks.clear();
        s.nativeColdBlocks = nullptr;
        s.nativeColdBlockCount = 0;
        s.active = SIZE_MAX;
        s.lastframe = prevLast;
    }
    else if (c->slots.size() < size_t(kColdOverflowSlot) - 1)
    {
        slotId = uint16_t(c->slots.size() + 1);
        ColdProtoSlot s;
        s.proto = p;
        s.lastframe = prevLast;
        c->slots.push_back(std::move(s));
    }
    else
    {
        slotId = kColdOverflowSlot;
        if (!c->overflow)
            c->overflow = new std::unordered_map<Proto*, ColdCode>();
        c->overflow->emplace(p, ColdCode{});
        if (prevLast != 0)
        {
            if (!c->protolast)
                c->protolast = new (std::nothrow) std::unordered_map<const void*, uint32_t>();
            if (c->protolast)
                (*c->protolast)[p] = prevLast;
        }
    }
    p->coldslot = slotId;
    if ((p->execflags & PEF_WORK_CLOCKED) != 0)
    {
        uint8_t* blocks = nullptr;
        uint32_t count = 0;
        if (lookupNativeColdBlocks(p, &blocks, &count) && blocks && count > 0)
        {
            memset(blocks, 0, count);
            if (slotId != kColdOverflowSlot)
            {
                ColdProtoSlot& s = c->slots[slotId - 1];
                s.nativeColdBlocks = blocks;
                s.nativeColdBlockCount = count;
            }
            else if (c->overflow)
            {
                ColdCode& code = c->overflow->at(p);
                code.nativeColdBlocks = blocks;
                code.nativeColdBlockCount = count;
            }
        }
    }
    for (int pc = 0; pc < p->sizecode;)
    {
        int op = LUAU_INSN_OP(p->code[pc]);
        // CAPTURE is data consumed by a closure instruction, not a dispatch.
        if (op != LOP_CAPTURE)
            p->code[pc] |= LUAU_INSN_COLD;
        pc += Luau::getOpLength(LuauOpcode(op));
    }
}

void luaC_coldinstruction(lua_State* L, Closure* cl, const Instruction* pc)
{
    Proto* p = L->ci->p;
    *const_cast<Instruction*>(pc) &= ~Instruction(LUAU_INSN_COLD);
    ColdState* c = coldstates[L->global->coldslot];
    uint16_t slotId = p->coldslot;
    int at = int(pc - p->code);
    bool first;
    if (slotId != 0 && slotId != kColdOverflowSlot)
    {
        ColdProtoSlot& s = c->slots[slotId - 1];
        first = s.active == SIZE_MAX;
        if (first)
        {
            s.active = c->activeSlots.size();
            c->activeSlots.push_back(slotId);
        }
        s.ran.push_back(at);
    }
    else
    {
        ColdCode& code = c->overflow->at(p);
        first = code.active == SIZE_MAX;
        if (first)
        {
            code.active = c->activeOverflow.size();
            c->activeOverflow.push_back(p);
        }
        code.ran.push_back(at);
    }
    if (luaE_scriptwork(L))
    {
        luaC_touch(L, cl);
        luaC_touch(L, p);
        // A new prototype is already marked warm as an object. Remember that its
        // code ran too, so its first old-object touch next frame is not rare.
        if (first)
            coldrecent(L->global, obj2gco(p), false);
        L->global->work.coldcode++;
        luaE_workmarkbit(L->global, LUA_WBIT_COLDCODE);
        if (luaP_state)
            luaP_coldcode(L, p, at);
    }
}

void luaC_registercoldblocks(lua_State* L, Proto* p, uint8_t* blocks, uint32_t count)
{
    if (!p || !blocks || count == 0)
        return;
    {
        std::lock_guard<std::mutex> guard(coldlock);
        nativeColdRegistry[p] = NativeColdBlocks{blocks, count};
    }
    global_State* g = L->global;
    if (!g->coldslot)
        return;
    ColdState* c = coldstates[g->coldslot];
    uint16_t slotId = p->coldslot;
    if (slotId != 0 && slotId != kColdOverflowSlot)
    {
        ColdProtoSlot& s = c->slots[slotId - 1];
        if (s.proto == p)
        {
            s.nativeColdBlocks = blocks;
            s.nativeColdBlockCount = count;
        }
    }
    else if (slotId == kColdOverflowSlot && c->overflow)
    {
        auto it = c->overflow->find(p);
        if (it != c->overflow->end())
        {
            it->second.nativeColdBlocks = blocks;
            it->second.nativeColdBlockCount = count;
        }
    }
}

void luaC_unregistercoldblocks(lua_State* L, Proto* p)
{
    if (!p)
        return;
    {
        std::lock_guard<std::mutex> guard(coldlock);
        nativeColdRegistry.erase(p);
    }
    global_State* g = L->global;
    if (!g->coldslot)
        return;
    ColdState* c = coldstates[g->coldslot];
    uint16_t slotId = p->coldslot;
    if (slotId != 0 && slotId != kColdOverflowSlot)
    {
        ColdProtoSlot& s = c->slots[slotId - 1];
        if (s.proto == p)
        {
            s.nativeColdBlocks = nullptr;
            s.nativeColdBlockCount = 0;
            s.ranBlocks.clear();
        }
    }
    else if (slotId == kColdOverflowSlot && c->overflow)
    {
        auto it = c->overflow->find(p);
        if (it != c->overflow->end())
        {
            it->second.nativeColdBlocks = nullptr;
            it->second.nativeColdBlockCount = 0;
            it->second.ranBlocks.clear();
        }
    }
}

void luaC_coldblock(lua_State* L, Closure* cl, Proto* p, uint32_t startPc, uint32_t endPc, uint32_t blkIdx)
{
    global_State* g = L->global;
    if (!g->coldon)
    {
        uint8_t* blocks = nullptr;
        uint32_t count = 0;
        if (lookupNativeColdBlocks(p, &blocks, &count) && blocks && blkIdx < count)
            blocks[blkIdx] = 1;
        return;
    }

    if (!g->coldslot)
        return;

    if (p->coldslot == 0)
    {
        // Proto was created in the current frame (or is not yet armed for cold code):
        // match the interpreter, which charges 0 coldcode until luaC_coldprepare runs on a later frame.
        uint8_t* blocks = nullptr;
        uint32_t count = 0;
        if (lookupNativeColdBlocks(p, &blocks, &count) && blocks && blkIdx < count)
            blocks[blkIdx] = 1;
        return;
    }

    uint16_t slotId = p->coldslot;
    if (slotId == 0)
        return;

    ColdState* c = coldstates[g->coldslot];
    uint32_t coldCount = 0;
    bool first = false;

    if (slotId != kColdOverflowSlot)
    {
        ColdProtoSlot& s = c->slots[slotId - 1];
        first = s.active == SIZE_MAX;
        if (first)
        {
            s.active = c->activeSlots.size();
            c->activeSlots.push_back(slotId);
        }
        if (s.nativeColdBlocks && blkIdx < s.nativeColdBlockCount && s.nativeColdBlocks[blkIdx] == 0)
        {
            s.nativeColdBlocks[blkIdx] = 1;
            s.ranBlocks.push_back(blkIdx);
        }
        for (uint32_t pc = startPc; pc < endPc;)
        {
            Instruction insn = p->code[pc];
            int op = LUAU_INSN_OP(insn);
            if (op == LOP_CAPTURE)
            {
                pc += 1;
                continue;
            }
            if (insn & LUAU_INSN_COLD)
            {
                p->code[pc] = insn & ~Instruction(LUAU_INSN_COLD);
                s.ran.push_back(int(pc));
                coldCount++;
            }
            pc += uint32_t(Luau::getOpLength(LuauOpcode(op)));
        }
    }
    else if (c->overflow)
    {
        ColdCode& code = c->overflow->at(p);
        first = code.active == SIZE_MAX;
        if (first)
        {
            code.active = c->activeOverflow.size();
            c->activeOverflow.push_back(p);
        }
        if (code.nativeColdBlocks && blkIdx < code.nativeColdBlockCount && code.nativeColdBlocks[blkIdx] == 0)
        {
            code.nativeColdBlocks[blkIdx] = 1;
            code.ranBlocks.push_back(blkIdx);
        }
        for (uint32_t pc = startPc; pc < endPc;)
        {
            Instruction insn = p->code[pc];
            int op = LUAU_INSN_OP(insn);
            if (op == LOP_CAPTURE)
            {
                pc += 1;
                continue;
            }
            if (insn & LUAU_INSN_COLD)
            {
                p->code[pc] = insn & ~Instruction(LUAU_INSN_COLD);
                code.ran.push_back(int(pc));
                coldCount++;
            }
            pc += uint32_t(Luau::getOpLength(LuauOpcode(op)));
        }
    }

    if (coldCount > 0 && luaE_scriptwork(L))
    {
        luaC_touch(L, cl);
        luaC_touch(L, p);
        if (first)
            coldrecent(g, obj2gco(p), false);
        g->work.coldcode += coldCount;
        luaE_workmarkbit(g, LUA_WBIT_COLDCODE);
    }
}

void luaC_coldtouch(lua_State* L, GCObject* o)
{
    global_State* g = L->global;
    // a function the host's own Luau runs is not marked: a script's first call of it in the frame finds its code as cold as a client's
    // script binding does (luaC_coldcall), whatever the host ran before
    if (g->coldon && o->gch.tt != LUA_TTABLE && !luaE_scriptwork(L))
        return;
    l_setbit(o->gch.marked, COLDBIT);
    if (!g->coldon)
        return;
    coldpush(L, o);
    // counted for a script's work: its instruction (or a C function it called) touched the table, or the function it runs is a script's
    if (!luaE_scriptwork(L))
        return;
    switch (o->gch.tt)
    {
    case LUA_TTABLE:
        g->work.coldtables++;
        luaE_workmarkbit(g, LUA_WBIT_COLDTABLES);
        if (luaP_state)
        {
            luaP_coldtouch(L, o);
            luaP_cold(L, o, LUA_COLD_TABLE, int(offsetof(lua_WorkCounters, coldtables) / sizeof(uint64_t)));
        }
        break;
    case LUA_TFUNCTION:
        g->work.coldclosures++;
        luaE_workmarkbit(g, LUA_WBIT_COLDCLOSURES);
        break;
    case LUA_TPROTO:
        g->work.coldprotos++;
        luaE_workmarkbit(g, LUA_WBIT_COLDPROTOS);
        coldrecent(g, o);
        luaC_coldprepare(L, gco2p(o));
        break;
    }
}

void luaC_coldfreed(lua_State* L, Proto* p)
{
    if ((p->execflags & PEF_WORK_CLOCKED) != 0)
    {
        std::lock_guard<std::mutex> guard(coldlock);
        nativeColdRegistry.erase(p);
    }
    if (!L->global->coldslot)
    {
        p->coldslot = 0;
        return;
    }
    ColdState* c = coldstates[L->global->coldslot];
    uint16_t slotId = p->coldslot;
    if (slotId != 0 && slotId != kColdOverflowSlot)
    {
        ColdProtoSlot& s = c->slots[slotId - 1];
        if (s.active != SIZE_MAX)
            c->activeSlots[s.active] = 0;
        s.proto = nullptr;
        s.ran.clear();
        s.ranBlocks.clear();
        s.nativeColdBlocks = nullptr;
        s.nativeColdBlockCount = 0;
        s.active = SIZE_MAX;
        s.lastframe = 0;
        s.blockopsTried = false;
        free(s.blockops);
        s.blockops = nullptr;
        c->freeslots.push_back(slotId);
    }
    else if (slotId == kColdOverflowSlot && c->overflow)
    {
        auto found = c->overflow->find(p);
        if (found != c->overflow->end())
        {
            if (found->second.active != SIZE_MAX)
                c->activeOverflow[found->second.active] = NULL;
            c->overflow->erase(found);
        }
    }
    if (c->protolast)
        c->protolast->erase(p);
    p->coldslot = 0;
}

void luaC_coldcall(lua_State* L, Closure* cl, int host, const TValue* self, const Proto* caller)
{
    global_State* g = L->global;
    if (!g->coldon || testbit(cl->marked, COLDBIT))
        return;
    l_setbit(cl->marked, COLDBIT);
    coldpush(L, obj2gco(cl));
    // a C function the host's own code calls (a method its __namecall dispatches to, the binding's calls while it serves a
    // script's read, a getter its helper chunks call) runs inside an engine path the host prices where the script called it
    if (!host && (!caller || (caller->source && strncmp(getstr(caller->source), "=__mlua", 7) == 0)))
        return;
    // (a method call dispatched by its object's __namecall: the host prices a member's first use itself)
    if (!host && self && ttisuserdata(self))
    {
        const TValue* tm = luaT_gettmbyobj(L, self, TM_NAMECALL);
        if (ttisfunction(tm) && clvalue(tm) == cl)
            return;
    }
    // (an engine function the host serves, a datatype's constructor or an object's method, is priced as the host's own Luau that
    // stood for it, and booked as the C function it is: lua_setenginecfunction)
    bool served = !host && cl->isC && luaE_cfunctionkind(cl) == LUAE_SERVEDCFUNCTION;
    int slot = host || served ? LUA_WORK_COLDHOSTFUNCS : LUA_WORK_COLDCFUNCS;
    g->work.hostops[slot]++;
    luaE_workmarkhostop(g, slot);
    if (luaP_state)
        luaP_cold(L, obj2gco(cl), host ? LUA_COLD_HOSTFUNCTION : LUA_COLD_CFUNCTION, int(offsetof(lua_WorkCounters, hostops) / sizeof(uint64_t)) + slot);
}

void luaC_coldmade(lua_State* L, GCObject* o)
{
    l_setbit(o->gch.marked, COLDBIT);
    global_State* g = L->global;
    if (g->coldon)
        coldpush(L, o);
}

// the kept pages' bytes past which they go back before the frame ends (coldtrim): at least 8 MiB, so a frame of a game's usual work
// keeps its pages to its end as before, and 64 bytes an entry of the list, so trimming a long list stays a small share of the work
// that freed the pages
static const size_t kColdTrimBytes = size_t(8) << 20;

static size_t coldtrimbytes(ColdState* c)
{
    size_t perentry = c->touchedcount * 64;
    return perentry > kColdTrimBytes ? perentry : kColdTrimBytes;
}

bool luaC_colddefer(lua_State* L, lua_Page* page)
{
    global_State* g = L->global;
    if (!g->coldon)
        return false;
    ColdState* c = coldstates[g->coldslot];
    if (c->pagecount == c->pagecapacity && !coldgrow((void**)&c->pages, &c->pagecapacity, sizeof(lua_Page*)))
    {
        // (out of memory for the list: the kept pages go back now, which makes room)
        if (c->pagecount == 0)
            return false;
        coldtrim(L, c);
    }
    int pageblocks, busyblocks, blocksize, pagesize;
    luaM_getpageinfo(page, &pageblocks, &busyblocks, &blocksize, &pagesize);
    c->pages[c->pagecount++] = page;
    c->pagebytes += size_t(pagesize);
    if (c->pagebytes >= coldtrimbytes(c))
        coldtrim(L, c);
    return true;
}

// Gives the pages kept since the frame began back to the allocator before the frame ends. Upstream frees a collected object's page at
// once; r-engine keeps it to the frame's end, while the list of marked objects may point into it, so a frame that never ends (a loop that
// never yields until the script timeout) kept every page the collector freed: a string grown one letter at a time took a process past
// 2 GB in about a second while the heap (totalbytes, gcinfo) stayed at 2 MB, where a playing client and a server keep their memory flat
// (Roblox 0.747). The list's entries into the kept pages go first (their objects are collected), and so do its entries for a free
// block (an object collected in a page still in use: its header reads LUA_TNIL until the block is made again, and a block made again
// has its header written whole), for an object no mark is on (a block made again into an object of a kind no touch marks) and repeats
// (a block made again into a marked object); what is left is each marked object once, so the marks coldclear clears and every count
// stay as they were. Nothing the VM counts moves: the pages left the heap's totals when their objects were freed.
static void coldtrim(lua_State* L, ColdState* c)
{
    struct Range
    {
        uintptr_t begin;
        uintptr_t end;
    };
    std::vector<Range> ranges;
    ranges.reserve(c->pagecount);
    for (size_t i = 0; i < c->pagecount; ++i)
    {
        int pageblocks, busyblocks, blocksize, pagesize;
        luaM_getpageinfo(c->pages[i], &pageblocks, &busyblocks, &blocksize, &pagesize);
        uintptr_t begin = uintptr_t(c->pages[i]);
        ranges.push_back({begin, begin + uintptr_t(pagesize)});
    }
    std::sort(ranges.begin(), ranges.end(), [](const Range& a, const Range& b) {
        return a.begin < b.begin;
    });
    size_t kept = 0;
    for (size_t i = 0; i < c->touchedcount; ++i)
    {
        GCObject* o = c->touched[i];
        uintptr_t at = uintptr_t(o);
        auto next = std::upper_bound(ranges.begin(), ranges.end(), at, [](uintptr_t value, const Range& range) {
            return value < range.begin;
        });
        if (next != ranges.begin() && at < (next - 1)->end)
            continue;
        if (o->gch.tt == LUA_TNIL || !testbit(o->gch.marked, COLDBIT))
            continue;
        // (cleared while the list is walked, so a repeat finds it clear; set again below)
        o->gch.marked &= cast_byte(~bitmask(COLDBIT));
        c->touched[kept++] = o;
    }
    for (size_t i = 0; i < kept; ++i)
        l_setbit(c->touched[i]->gch.marked, COLDBIT);
    c->touchedcount = kept;
    for (size_t i = 0; i < c->pagecount; ++i)
        luaM_releasepage(L, c->pages[i]);
    c->pagecount = 0;
    c->pagebytes = 0;
}

// clears the marks of the objects marked since the last frame and returns the pages freed since then to the allocator
static void coldclear(lua_State* L, ColdState* c)
{
    for (uint16_t slotId : c->activeSlots)
    {
        if (!slotId)
            continue;
        ColdProtoSlot& s = c->slots[slotId - 1];
        Proto* p = s.proto;
        for (int pc : s.ran)
            p->code[pc] |= LUAU_INSN_COLD;
        s.ran.clear();
        if (s.nativeColdBlocks)
        {
            for (uint32_t bi : s.ranBlocks)
                if (bi < s.nativeColdBlockCount)
                    s.nativeColdBlocks[bi] = 0;
        }
        s.ranBlocks.clear();
        s.active = SIZE_MAX;
    }
    c->activeSlots.clear();
    if (!c->activeOverflow.empty())
    {
        for (Proto* p : c->activeOverflow)
        {
            if (!p)
                continue;
            ColdCode& code = c->overflow->at(p);
            for (int pc : code.ran)
                p->code[pc] |= LUAU_INSN_COLD;
            code.ran.clear();
            if (code.nativeColdBlocks)
            {
                for (uint32_t bi : code.ranBlocks)
                    if (bi < code.nativeColdBlockCount)
                        code.nativeColdBlocks[bi] = 0;
            }
            code.ranBlocks.clear();
            code.active = SIZE_MAX;
        }
        c->activeOverflow.clear();
    }
    // (a marked object may have been collected since: its block is still in a page of the VM's, kept by luaC_colddefer, and a mark
    // written into a free block or a new object of another kind means nothing)
    for (size_t i = 0; i < c->touchedcount; ++i)
        c->touched[i]->gch.marked &= cast_byte(~bitmask(COLDBIT));
    c->touchedcount = 0;
    for (size_t i = 0; i < c->pagecount; ++i)
        luaM_releasepage(L, c->pages[i]);
    c->pagecount = 0;
    c->pagebytes = 0;
}

static void coldrestore(ColdState* c, bool preserveLast)
{
    for (ColdProtoSlot& s : c->slots)
    {
        s.blockopsTried = false;
        if (s.blockops)
        {
            free(s.blockops);
            s.blockops = nullptr;
        }
        if (s.proto)
        {
            if (preserveLast && s.lastframe != 0)
            {
                if (!c->protolast)
                    c->protolast = new (std::nothrow) std::unordered_map<const void*, uint32_t>();
                if (c->protolast)
                    (*c->protolast)[s.proto] = s.lastframe;
            }
            coldunarm(s.proto);
            s.proto->coldslot = 0;
        }
    }
    c->slots.clear();
    c->freeslots.clear();
    c->activeSlots.clear();
    if (c->overflow)
    {
        for (auto& entry : *c->overflow)
        {
            Proto* p = entry.first;
            coldunarm(p);
            p->coldslot = 0;
        }
        c->overflow->clear();
    }
    c->activeOverflow.clear();
}

void luaC_coldfree(lua_State* L)
{
    global_State* g = L->global;
    if (!g->coldslot)
        return;
    ColdState* c = coldstates[g->coldslot];
    coldclear(L, c);
    coldrestore(c, false);
    free(c->touched);
    free(c->pages);
    delete c->protolast;
    delete c->overflow;
    delete c;
    {
        std::lock_guard<std::mutex> guard(coldlock);
        coldstates[g->coldslot] = NULL;
    }
    g->coldslot = 0;
    g->coldon = 0;
}

static bool coldunmark(void* context, lua_Page* page, GCObject* gco)
{
    gco->gch.marked &= cast_byte(~bitmask(COLDBIT));
    if (gco->gch.tt == LUA_TPROTO)
        luaC_coldprepare(static_cast<lua_State*>(context), gco2p(gco));
    return false;
}

LUA_API void lua_coldtracking(lua_State* L, int on)
{
    global_State* g = L->global;
    if (on && !g->coldon)
    {
        if (!g->coldslot)
        {
            ColdState* c = new (std::nothrow) ColdState();
            if (!c)
                return;
            c->frame = 1;
            std::lock_guard<std::mutex> guard(coldlock);
            for (unsigned int slot = 1; slot < kColdSlots; ++slot)
                if (!coldstates[slot])
                {
                    coldstates[slot] = c;
                    g->coldslot = slot;
                    break;
                }
            if (!g->coldslot)
            {
                delete c;
                return;
            }
        }
        // every object is cold: the marks set while tracking was off are not in the list
        g->coldon = 1;
        luaM_visitgco(L, L, coldunmark);
    }
    else if (!on && g->coldon)
    {
        coldclear(L, coldstates[g->coldslot]);
        coldrestore(coldstates[g->coldslot], true);
        g->coldon = 0;
    }
}

LUA_API void lua_coldframe(lua_State* L)
{
    global_State* g = L->global;
    if (luaP_state)
        luaP_coldframe(L);
    if (g->coldon)
    {
        ColdState* c = coldstates[g->coldslot];
        coldclear(L, c);
        c->frame++;
    }
}

static const WorkBlockTable kNoWorkBlockTable = {0, nullptr, nullptr, nullptr};

static WorkBlockTable* buildWorkBlockTable(const Proto* p)
{
    const int sizecode = p->sizecode;
    const Instruction* code = p->code;
    if (sizecode < 8 || sizecode > 65534 || !code)
        return nullptr;

    std::vector<uint8_t> isLeader(size_t(sizecode) + 1, 0);
    isLeader[0] = 1;

    for (int pc = 0; pc < sizecode;)
    {
        Instruction insn = code[pc];
        LuauOpcode op = LuauOpcode(LUAU_INSN_OP(insn));
        if (op == LOP_CAPTURE)
        {
            pc += 1;
            continue;
        }
        int len = Luau::getOpLength(op);
        int next = pc + len;
        if (next > sizecode)
            return nullptr;

        int target = Luau::getJumpTarget(insn, uint32_t(pc));
        if (target >= 0 && target <= sizecode)
            isLeader[target] = 1;

        switch (op)
        {
        case LOP_CALL:
        case LOP_CALLFB:
        case LOP_RETURN:
        case LOP_JUMP:
        case LOP_JUMPBACK:
        case LOP_JUMPX:
        case LOP_FORNLOOP:
        case LOP_FORGLOOP:
        case LOP_FORGPREP:
        case LOP_FORGPREP_INEXT:
        case LOP_FORGPREP_NEXT:
        case LOP_FASTCALL:
        case LOP_FASTCALL1:
        case LOP_FASTCALL2:
        case LOP_FASTCALL2K:
        case LOP_FASTCALL3:
        case LOP_FASTPCALL:
        case LOP_GETUDATAKS:
        case LOP_SETUDATAKS:
        case LOP_NAMECALLUDATA:
        case LOP_BREAK:
            isLeader[next] = 1;
            break;
        case LOP_LOADB:
            if (LUAU_INSN_C(insn) != 0)
                isLeader[next] = 1;
            break;
        case LOP_NEWCLOSURE:
        case LOP_DUPCLOSURE:
        {
            int after = next;
            while (after < sizecode && LUAU_INSN_OP(code[after]) == LOP_CAPTURE)
                after++;
            isLeader[after] = 1;
            break;
        }
        default:
            break;
        }

        pc = next;
    }

    std::vector<int16_t> blockAtEnd(size_t(sizecode) + 1, -1);
    std::vector<WorkBlock> blocks;
    std::vector<WorkOpPair> pairs;

    uint16_t counts[LOP__COUNT] = {};
    uint8_t usedOps[LOP__COUNT];
    uint32_t nUsed = 0;
    int blockStart = 0;
    bool blockValid = true;

    auto resetBlock = [&](int nextStart) {
        for (uint32_t i = 0; i < nUsed; ++i)
            counts[usedOps[i]] = 0;
        nUsed = 0;
        blockStart = nextStart;
        blockValid = true;
    };

    auto recordBlock = [&](int endIdx) {
        if (!blockValid || endIdx - blockStart < 4 || nUsed == 0)
            return;
        if (blocks.size() >= 32767 || pairs.size() + nUsed > 65535)
            return;
        int16_t bi = int16_t(blocks.size());
        WorkBlock b;
        b.start = uint16_t(blockStart);
        b.first = uint16_t(pairs.size());
        b.npairs = uint16_t(nUsed);
        b._pad = 0;
        blocks.push_back(b);
        for (uint32_t i = 0; i < nUsed; ++i)
        {
            uint8_t uo = usedOps[i];
            pairs.push_back(WorkOpPair{uint16_t(uo), counts[uo]});
        }
        blockAtEnd[endIdx] = bi;
    };

    for (int pc = 0; pc < sizecode;)
    {
        if (isLeader[pc] && pc > blockStart)
            resetBlock(pc);

        Instruction insn = code[pc];
        uint8_t op = uint8_t(LUAU_INSN_OP(insn));
        if (op == LOP_CAPTURE)
        {
            resetBlock(pc + 1);
            pc += 1;
            continue;
        }

        int len = Luau::getOpLength(LuauOpcode(op));
        int next = pc + len;
        if (op == LOP_GETUDATAKS || op == LOP_SETUDATAKS || op == LOP_NAMECALLUDATA || op == LOP_BREAK)
            blockValid = false;

        if (counts[op] == 0)
            usedOps[nUsed++] = op;
        counts[op]++;

        switch (LuauOpcode(op))
        {
        case LOP_CALL:
        case LOP_CALLFB:
        case LOP_RETURN:
        case LOP_JUMP:
        case LOP_JUMPBACK:
        case LOP_JUMPX:
        case LOP_FORNLOOP:
        case LOP_FORGLOOP:
        case LOP_FORGPREP:
        case LOP_FORGPREP_INEXT:
        case LOP_FORGPREP_NEXT:
        case LOP_FASTCALL:
        case LOP_FASTCALL1:
        case LOP_FASTCALL2:
        case LOP_FASTCALL2K:
        case LOP_FASTCALL3:
        case LOP_FASTPCALL:
            recordBlock(next);
            resetBlock(next);
            break;
        case LOP_LOADB:
            if (LUAU_INSN_C(insn) != 0)
            {
                recordBlock(next);
                resetBlock(next);
            }
            break;
        case LOP_NEWCLOSURE:
        case LOP_DUPCLOSURE:
        {
            int after = next;
            while (after < sizecode && LUAU_INSN_OP(code[after]) == LOP_CAPTURE)
                after++;
            resetBlock(after);
            pc = after;
            continue;
        }
        case LOP_GETUDATAKS:
        case LOP_SETUDATAKS:
        case LOP_NAMECALLUDATA:
        case LOP_BREAK:
            resetBlock(next);
            break;
        case LOP_JUMPIF:
        case LOP_JUMPIFNOT:
        case LOP_JUMPIFEQ:
        case LOP_JUMPIFNOTEQ:
        case LOP_JUMPIFLE:
        case LOP_JUMPIFNOTLE:
        case LOP_JUMPIFLT:
        case LOP_JUMPIFNOTLT:
        case LOP_JUMPXEQKNIL:
        case LOP_JUMPXEQKB:
        case LOP_JUMPXEQKN:
        case LOP_JUMPXEQKS:
        case LOP_FORNPREP:
        case LOP_CMPPROTO:
        case LOP_FINCONSTRUCT:
            // If taken, flushes up to `next`; if not taken, continues accumulating straight-line!
            recordBlock(next);
            break;
        default:
            break;
        }

        pc = next;
    }

    if (blocks.empty())
        return nullptr;

    size_t blocksBytes = blocks.size() * sizeof(WorkBlock);
    size_t pairsBytes = pairs.size() * sizeof(WorkOpPair);
    size_t endBytes = (size_t(sizecode) + 1) * sizeof(int16_t);
    size_t totalBytes = sizeof(WorkBlockTable) + blocksBytes + pairsBytes + endBytes;

    char* mem = static_cast<char*>(malloc(totalBytes));
    if (!mem)
        return nullptr;

    WorkBlockTable* tbl = reinterpret_cast<WorkBlockTable*>(mem);
    WorkBlock* outBlocks = reinterpret_cast<WorkBlock*>(mem + sizeof(WorkBlockTable));
    WorkOpPair* outPairs = reinterpret_cast<WorkOpPair*>(mem + sizeof(WorkBlockTable) + blocksBytes);
    int16_t* outEnd = reinterpret_cast<int16_t*>(mem + sizeof(WorkBlockTable) + blocksBytes + pairsBytes);

    memcpy(outBlocks, blocks.data(), blocksBytes);
    memcpy(outPairs, pairs.data(), pairsBytes);
    memcpy(outEnd, blockAtEnd.data(), endBytes);

    tbl->sizecode = uint32_t(sizecode);
    tbl->blockAtEnd = outEnd;
    tbl->blocks = outBlocks;
    tbl->pairs = outPairs;
    return tbl;
}

const WorkBlockTable* luaC_getblockops(lua_State* L, Proto* p)
{
    global_State* g = L->global;
    if (!g->coldslot || p->coldslot == 0 || p->coldslot == kColdOverflowSlot || p->debuginsn != nullptr || p->lazychunk != nullptr ||
        p->sizecode < 8 || p->sizecode > 65534)
        return &kNoWorkBlockTable;

    ColdState* c = coldstates[g->coldslot];
    ColdProtoSlot& s = c->slots[p->coldslot - 1];
    if (s.blockops != nullptr)
        return s.blockops;
    if (s.blockopsTried)
        return &kNoWorkBlockTable;

    s.blockopsTried = true;
    s.blockops = buildWorkBlockTable(p);
    return s.blockops ? s.blockops : &kNoWorkBlockTable;
}

void luaC_invalidateblockops(lua_State* L, Proto* p)
{
    global_State* g = L->global;
    if (!g->coldslot || p->coldslot == 0 || p->coldslot == kColdOverflowSlot)
        return;

    ColdState* c = coldstates[g->coldslot];
    ColdProtoSlot& s = c->slots[p->coldslot - 1];
    free(s.blockops);
    s.blockops = nullptr;
    s.blockopsTried = false;
}
