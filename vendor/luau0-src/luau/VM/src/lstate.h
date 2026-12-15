// This file is part of the Luau programming language and is licensed under MIT License; see LICENSE.txt for details
// This code is based on Lua 5.x implementation licensed under MIT License; see lua_LICENSE.txt for details
#pragma once

#include "lobject.h"
#include "ltm.h"
#include "ludata.h"

// registry
#define registry(L) (&L->global->registry)

// extra stack space to handle TM calls and some other extras
#define EXTRA_STACK 5

#define BASIC_CI_SIZE 8

#define BASIC_STACK_SIZE (2 * LUA_MINSTACK)

// clang-format off
typedef struct stringtable
{
    TString** hash;
    uint32_t nuse; // number of elements
    int size;
    uint32_t saltmult;
    uint32_t saltadd;
    uint8_t hashshift;
} stringtable;
// clang-format on

/*
** information about a call
**
** the general Lua stack frame structure is as follows:
** - each function gets a stack frame, with function "registers" being stack slots on the frame
** - function arguments are associated with registers 0+
** - function locals and temporaries follow after; usually locals are a consecutive block per scope, and temporaries are allocated after this, but
*this is up to the compiler
**
** when function doesn't have varargs, the stack layout is as follows:
** ^ (func) ^^ [fixed args] [locals + temporaries]
** where ^ is the 'func' pointer in CallInfo struct, and ^^ is the 'base' pointer (which is what registers are relative to)
**
** when function *does* have varargs, the stack layout is more complex - the runtime has to copy the fixed arguments so that the 0+ addressing still
*works as follows:
** ^ (func) [fixed args] [varargs] ^^ [fixed args] [locals + temporaries]
**
** computing the sizes of these individual blocks works as follows:
** - the number of fixed args is always matching the `numparams` in a function's Proto object; runtime adds `nil` during the call execution as
*necessary
** - the number of variadic args can be computed by evaluating (ci->base - ci->func - 1 - numparams)
**
** the CallInfo structures are allocated as an array, with each subsequent call being *appended* to this array (so if f calls g, CallInfo for g
*immediately follows CallInfo for f)
** the `nresults` field in CallInfo is set by the caller to tell the function how many arguments the caller is expecting on the stack after the
*function returns
** the `flags` field in CallInfo contains internal execution flags that are important for pcall/etc, see LUA_CALLINFO_*
*/
// clang-format off
typedef struct CallInfo
{
    StkId base;    // base for this function
    StkId func;    // function index in the stack
    StkId top;     // top for this function
    Proto* p;

    union
    {
        const Instruction* savedpc;
        int errfunc; // For C functions, the error function index in the stack
    };

    int nresults;       // expected number of results from this function
    unsigned int flags; // call frame flags, see LUA_CALLINFO_*
} CallInfo;
// clang-format on

#define LUA_CALLINFO_RETURN (1 << 0) // should the interpreter return after returning from this callinfo? first frame must have this set
#define LUA_CALLINFO_HANDLE (1 << 1) // should the error thrown during execution get handled by continuation from this callinfo? func must be C
#define LUA_CALLINFO_NATIVE (1 << 2) // should this function be executed using execution callback for native code
#define LUA_CALLINFO_OPYIELD (1 << 3) // call frame has yielded on a non-call opcode and requires luau_finishop
#define LUA_CALLINFO_PROFILECALL (1 << 8) // a host's profile sampled this call: its return calls the profile's call hook (lprofile.cpp)
#define LUA_CALLINFO_WORK_CCALL (1 << 9)  // this host C frame already charged a work.ccalls entry, so an inner C forward does not double-count
#define LUA_CALLINFO_PCALL (1 << 4)   // call frame was setup by a synthetic protected call and requires luau_pospcallsuccess

#define TAGGED_PAGESET_BASE (LUA_TSTRING)
#define TAGGED_PAGESET_SIZE (LUA_T_COUNT - TAGGED_PAGESET_BASE)

#define curr_func(L) (clvalue(L->ci->func))
#define ci_func(ci) (clvalue((ci)->func))
#define f_isLua(ci) (!ci_func(ci)->isC)
#define isLua(ci) (ttisfunction((ci)->func) && f_isLua(ci))

struct GCStats
{
    // data for proportional-integral controller of heap trigger value
    int32_t triggerterms[32] = {0};
    uint32_t triggertermpos = 0;
    int32_t triggerintegral = 0;

    size_t atomicstarttotalsizebytes = 0;
    size_t endtotalsizebytes = 0;
    size_t heapgoalsizebytes = 0;

    double starttimestamp = 0;
    double atomicstarttimestamp = 0;
    double endtimestamp = 0;
};

#ifdef LUAI_GCMETRICS
struct GCCycleMetrics
{
    size_t starttotalsizebytes = 0;
    size_t heaptriggersizebytes = 0;

    double pausetime = 0.0; // time from end of the last cycle to the start of a new one

    double starttimestamp = 0.0;
    double endtimestamp = 0.0;

    double marktime = 0.0;
    double markassisttime = 0.0;
    double markmaxexplicittime = 0.0;
    size_t markexplicitsteps = 0;
    size_t markwork = 0;

    double atomicstarttimestamp = 0.0;
    size_t atomicstarttotalsizebytes = 0;
    double atomictime = 0.0;

    // specific atomic stage parts
    double atomictimeupval = 0.0;
    double atomictimeweak = 0.0;
    double atomictimegray = 0.0;
    double atomictimeembedder = 0.0;
    double atomictimeclear = 0.0;

    double sweeptime = 0.0;
    double sweepassisttime = 0.0;
    double sweepmaxexplicittime = 0.0;
    size_t sweepexplicitsteps = 0;
    size_t sweepwork = 0;

    size_t assistwork = 0;
    size_t explicitwork = 0;

    size_t propagatework = 0;
    size_t propagateagainwork = 0;

    size_t endtotalsizebytes = 0;
};

struct GCMetrics
{
    double stepexplicittimeacc = 0.0;
    double stepassisttimeacc = 0.0;

    // when cycle is completed, last cycle values are updated
    uint64_t completedcycles = 0;

    GCCycleMetrics lastcycle;
    GCCycleMetrics currcycle;
};
#endif

// Callbacks that can be used to to redirect code execution from Luau bytecode VM to a custom implementation (AoT/JiT/sandboxing/...)
struct lua_ExecutionCallbacks
{
    void* context;
    void (*close)(lua_State* L);                 // called when global VM state is closed
    void (*destroy)(lua_State* L, Proto* proto); // called when function is destroyed
    int (*enter)(lua_State* L, Proto* proto);    // called when function is about to start/resume (when execdata is present), return 0 to exit VM
    void (*disable)(lua_State* L, Proto* proto); // called when function has to be switched from native to bytecode in the debugger
    size_t (*getmemorysize)(lua_State* L, Proto* proto); // called to request the size of memory associated with native part of the Proto
    uint8_t (*gettypemapping)(lua_State* L, const char* str, size_t len); // called to get the userdata type index
    char* (*getcounterdata)(
        lua_State* L,
        Proto* proto,
        size_t* count
    ); // called to get the execution counter data and count {uint32_t, uint32_t, uint64_t}
    Proto* (*inlinefunction)(lua_State* L, Closure* caller, Closure* target, uint32_t pc); // called when inlining threshold is reached

    // called when GC marks the function unless opted out with PEF_EXECLOCKED to examine if an action on a function will be needed later
    void (*examinefunction)(lua_State* L, Proto* proto);
    // called when GC cycle has been completed and the collector is paused
    // functions previoulsy recorded by 'examinefunction' can be processed safely
    void (*commitfunctions)(lua_State* L);
};

struct lua_UdataDirectAccessData
{
    TValue indextm;
    TValue newindextm;
    TValue namecalltm;
    lua_UserdataDirectAccess index;
    lua_UserdataDirectAccess newindex;
    lua_UserdataDirectNamecall namecall;
};

struct LuauPageset
{
    struct lua_Page* freepages[LUA_SIZECLASSES]; // cage GCO free pages, per size class
    struct lua_Page* allpages;                   // all cage GCO pages (sweep target)
    struct lua_Page* sweeppage;                  // sweep cursor
};

/*
** `global state', shared by all threads of this state
*/
// clang-format off
typedef struct global_State
{
    stringtable strt; // hash table for strings

    lua_Alloc frealloc;   // function to reallocate memory
    void* ud;             // auxiliary data to `frealloc'

    uint8_t currentwhite;
    uint8_t gcstate; // state of garbage collector
    uint8_t gcdisabled;
    uint8_t coldon; // cold touches are tracked (lua_coldtracking; in the padding before gray: the state keeps its size)
    uint8_t profilecalls; // a profile's call hook is set (lua_setprofilecalls; in the same padding)
    uint8_t workoff; // work counters disabled (lua_setworkcounting; in the same padding)

    GCObject* gray;      // list of gray objects
    GCObject* grayagain; // list of objects to be traversed atomically
    GCObject* weak;      // list of weak tables (to be cleared)

    size_t GCthreshold;                       // when totalbytes >= GCthreshold, run GC step
    size_t totalbytes;                        // number of bytes currently allocated

    int gcgoal;                               // see LUAI_GCGOAL
    int gcstepmul;                            // see LUAI_GCSTEPMUL
    int gcstepsize;                           // see LUAI_GCSTEPSIZE
    unsigned int coldslot; // the state's ColdState in lgc.cpp's table, 0 for none (in the padding before freepages)

    struct lua_Page* freepages[LUA_SIZECLASSES]; // free page linked list for each size class for non-collectable objects
    struct lua_Page* freegcopages[LUA_SIZECLASSES]; // free page linked list for each size class for collectable objects
    struct lua_Page* allpages; // page linked list with all pages for all non-collectable object classes (available with LUAU_ASSERTENABLED)
    struct lua_Page* allgcopages; // page linked list with all pages for all collectable object classes
    struct lua_Page* sweepgcopage; // position of the sweep in `allgcopages'

    struct lua_State* mainthread;
    UpVal uvhead; // head of double-linked list of all open upvalues
    struct LuaTable* mt[LUA_T_COUNT]; // metatables for basic types
    TString* ttname[LUA_T_COUNT]; // names for basic types
    TString* tmname[TM_N]; // array with tag-method names

    lua_CageAlloc cagealloc;
    void* cageud;
    struct lua_Page* freegcopages_cage[LUA_SIZECLASSES]; // cage GCO free pages, per size class
    struct lua_Page* allgcopages_cage; // all cage GCO pages (sweep target)
    struct lua_Page* sweepgcopage_cage; // sweep cursor

    TValue pseudotemp; // storage for temporary values used in pseudo2addr

    TValue registry; // registry table, used by lua_ref and LUA_REGISTRYINDEX
    int registryfree; // next free slot in registry

    struct lua_jmpbuf* errorjmp; // jump buffer data for longjmp-style error handling

    uint64_t rngstate; // PCG random number generator state
    uint64_t ptrenckey[4]; // pointer encoding key for display (remove when unreferenced)

    lua_Callbacks cb;

    lua_ExecutionCallbacks ecb;

    alignas(16) uint8_t ecbdata[LUA_EXECUTION_CALLBACK_STORAGE];

    // Set of userdata __index/__newindex/__namecall metamethods for a direct access
    lua_UdataDirectAccessData udatadirect[UTAG_INTERNAL_LIMIT];

    LuauPageset taggedpageset[TAGGED_PAGESET_SIZE]; // Page sets which only hold allocations for a specific GCO type
    int sweeppageset; // Which array is being swept

    size_t memcatbytes[LUA_MEMORY_CATEGORIES]; // total amount of memory used by each memory category

    void (*udatagc[LUA_UTAG_LIMIT])(lua_State*, void*); // for each userdata tag, a gc callback to be called immediately before freeing memory
    lua_UserdataMark udatamark[LUA_UTAG_LIMIT]; // gc callbacks allowing the embedder to mark underlying native objects for the given userdata
    LuaTable* udatamt[LUA_UTAG_LIMIT]; // metatables for tagged userdata

    TValue weakregistry; // backing table for lua_weakref/lua_weakunref/lua_getweakref
    int weakregistryfree; // next free slot in weakregistry
    int weakregistrytop; // top of the weakregistry (highest used index)
    lua_EmbedderGc embeddergc; // embedder GC callback for keeping weak references alive

    TString* lightuserdataname[LUA_LUTAG_LIMIT]; // names for tagged lightuserdata

    // per-tag direct field dispatch tables; NULL until first field is registered for that tag
    struct LuaTable* udatadirectfields[UTAG_INTERNAL_LIMIT];

    // cached closures for fast protected calls
    struct Closure* builtinPcall;
    struct Closure* builtinXpcall;

    uint64_t ptrenckeynew[8]; // pointer encoding key for display
    bool ptrencactive;
    uint8_t floatmode; // the float mode the interpreter runs in and native code compiles in (lua_setfloatmode)
    bool floatchanged; // the outermost interpreter entry changed the thread's mode bits, which floatsaved holds
    bool tiered_on_load; // whether newly loaded Protos arm for tiered compilation
    bool tiered_work_clocked; // whether tiered non-exempt Protos compile with exact work-clock and cold instrumentation

    GCStats gcstats;
    uint32_t lastprotoid;
    uint32_t lastclassid;

#ifdef LUAI_GCMETRICS
    GCMetrics gcmetrics;
#endif

    lua_WorkCounters work; // what the interpreter did, for a host that charges its cost (lua_workcounters)

    double (*gcclock)(void* ud); // the clock the collector paces itself by (lua_setgcclock; NULL: lua_clock)
    void* gcclockud;

    struct LuaTable* typeofnames; // a host's names for its values, for the builtin typeof (lua_settypeofnames; NULL: none)
    TString* vectortypename; // the name typeof gives a vector (NULL: the type's own)
    struct LuaTable* safebase; // immutable shared global base for safe-sandbox setfenv preservation (NULL: disabled)

    unsigned int floatsaved;
    int floatdepth; // interpreter entries in progress (luau_execute)

    uint32_t tiered_threshold; // calls before on-demand single-proto native compile (0: disabled)
    void (*tiered_compile)(lua_State* L, struct Proto* p); // compiles one hot Proto in place
    uint64_t workdirty; // dirty bitmask of scalar/hostops work slots (uses padding reclaimed by packing floatmode/floatchanged/tiered_on_load after ptrencactive, keeping sizeof(global_State) identical)
} global_State;
// clang-format on

/*
** `per thread' state
*/
// clang-format off
struct lua_State
{
    CommonHeader;
    uint8_t status;

    uint8_t activememcat; // memory category that is used for new GC object allocations

    bool isactive;   // thread is currently executing, stack may be mutated without barriers
    bool singlestep; // call debugstep hook after each instruction

    StkId top;                                        // first free slot in the stack
    StkId base;                                       // base of current function
    global_State* global;
    CallInfo* ci;                                     // call info for current function
    StkId stack_last;                                 // last free slot in the stack
    StkId stack;                                      // stack base

    CallInfo* end_ci;                          // points after end of ci array
    CallInfo* base_ci;                         // array of CallInfo's

    int stacksize;
    int size_ci;                               // size of array `base_ci'

    unsigned short nCcalls;     // number of nested C calls
    unsigned short baseCcalls;  // nested C calls when resuming coroutine

    int cachedslot;    // when table operations or INDEX/NEWINDEX is invoked from Luau, what is the expected slot for lookup?

    LuaTable* gt;           // table of globals
    UpVal* openupval;       // list of open upvalues in this stack
    GCObject* gclist;

    TString* namecall; // when invoked from Luau using NAMECALL, what method do we need to invoke?

    LuaTable* finalizers; // optional table of all the callbacks to run when this thread completes (see coroutine.finally)

    void* userdata;

    // The thread's globals as a script reads them (getfenv(0), setfenv(0), the host's loadstring) and the host's tag of the
    // script run the thread belongs to: both set by the host on a script's thread and inherited by every thread made from it
    LuaTable* sgt;
    unsigned int owner;
};
// clang-format on

/*
** Union of all collectible objects
*/
union GCObject
{
    GCheader gch;
    struct TString ts;
    struct Udata u;
    struct Closure cl;
    struct LuaTable h;
    struct Proto p;
    struct UpVal uv;
    struct lua_State th; // thread
    struct LuauBuffer buf;
    struct LuauClass lclass;
    struct LuauObject lobject;
    struct LuauVector vec;
};

// macros to convert a GCObject into a specific value
#define gco2ts(o) check_exp((o)->gch.tt == LUA_TSTRING, &((o)->ts))
#define gco2u(o) check_exp((o)->gch.tt == LUA_TUSERDATA, &((o)->u))
#define gco2cl(o) check_exp((o)->gch.tt == LUA_TFUNCTION, &((o)->cl))
#define gco2h(o) check_exp((o)->gch.tt == LUA_TTABLE, &((o)->h))
#define gco2p(o) check_exp((o)->gch.tt == LUA_TPROTO, &((o)->p))
#define gco2uv(o) check_exp((o)->gch.tt == LUA_TUPVAL, &((o)->uv))
#define gco2th(o) check_exp((o)->gch.tt == LUA_TTHREAD, &((o)->th))
#define gco2buf(o) check_exp((o)->gch.tt == LUA_TBUFFER, &((o)->buf))
#define gco2class(o) check_exp((o)->gch.tt == LUA_TCLASS, &((o)->lclass))
#define gco2object(o) check_exp((o)->gch.tt == LUA_TOBJECT, &((o)->lobject))
#define gco2vec(o) check_exp((o)->gch.tt == LUA_TVECTOR, &((o)->vec))

// macro to convert any Lua object into a GCObject
#define obj2gco(v) check_exp(iscollectable(v), cast_to(GCObject*, (v) + 0))

// the work counts a Luau closure's instructions go to (lua_WorkCounters)
// (a native module's functions count apart, in nativeops: LUAU_PROTO_WORK_NATIVE, set by luau_load)
#define luaE_workops(L, cl) (((cl)->l.p->flags & LUAU_PROTO_WORK_EXEMPT) ? (L)->global->work.hostops : ((cl)->l.p->flags & LUAU_PROTO_WORK_NATIVE) ? (L)->global->work.nativeops : (L)->global->work.ops)

// whose work L does from frame ci down: 1 when the innermost Luau frame is a script's (not exempt), 2 when it is
// exempt and a script's frame is below it (the host's work for a script), else 0
inline int luaE_workframe(lua_State* L, CallInfo* ci)
{
    if (L->global->workoff || !L->stack) // counters off, or the thread's stack is still being made (its frames are not set up)
        return 0;
    int found = 1;
    for (; ci >= L->base_ci; --ci)
        if (isLua(ci))
        {
            if ((ci_func(ci)->l.p->flags & LUAU_PROTO_WORK_EXEMPT) == 0)
                return found;
            found = 2;
        }
    return 0;
}

// whether the innermost Luau frame from ci down is a script's (not exempt): stops at the first Luau frame (identical to luaE_workframe(L, ci) == 1)
inline bool luaE_scriptframe_fast(lua_State* L, CallInfo* ci)
{
    if (L->global->workoff || !L->stack)
        return false;
    for (; ci >= L->base_ci; --ci)
        if (isLua(ci))
            return (ci_func(ci)->l.p->flags & LUAU_PROTO_WORK_EXEMPT) == 0;
    return false;
}

// whether a script function's own instruction is running (the innermost frame is a script's Luau frame, not a C function's)
#define luaE_scriptinsn(L) (!(L)->global->workoff && (L)->stack && isLua((L)->ci) && !(ci_func((L)->ci)->l.p->flags & LUAU_PROTO_WORK_EXEMPT))

// the same, for an interpreted function only: a vector's members and methods are instructions of their own in native code (nativeops)
#define luaE_interpretedinsn(L) (luaE_scriptinsn(L) && !(ci_func((L)->ci)->l.p->flags & LUAU_PROTO_WORK_NATIVE))

#define luaE_scriptframe(L, ci) luaE_scriptframe_fast(L, ci)
#define luaE_scriptwork(L) luaE_scriptframe(L, (L)->ci)

// whether the innermost frame of L is one of the host's own C functions (lua_sethostcfunction)
LUAI_FUNC bool luaE_hostcall(lua_State* L);

// what a C closure is (kept in its preload byte): LUAE_LIBRARYCFUNCTION, LUAE_HOSTCFUNCTION, or one of a host's engine functions
// (lua_setenginecfunction), served or not
#define LUAE_LIBRARYCFUNCTION 1
#define LUAE_HOSTCFUNCTION 2
#define LUAE_ENGINECFUNCTION 3
#define LUAE_SERVEDCFUNCTION 4
LUAI_FUNC int luaE_cfunctionkind(Closure* cl);

inline int luaE_cfunctionkind_fast(Closure* cl)
{
    return cl->preload ? int(cl->preload) : luaE_cfunctionkind(cl);
}

// whether frame `ci` is an engine function's (lua_setenginecfunction): a C function it calls is part of its work
#define luaE_engineframe(L, ci)     ((ci) > (L)->base_ci && ttisfunction((ci)->func) && clvalue((ci)->func)->isC && luaE_cfunctionkind_fast(clvalue((ci)->func)) >= LUAE_ENGINECFUNCTION)
// whether frame `ci` is an engine function's that was charged as a script's C call: the host's own Luau it runs is part of that call
#define luaE_enginecallframe(L, ci) (((ci)->flags & LUA_CALLINFO_WORK_CCALL) && luaE_engineframe(L, ci))

// inline equivalent of `luaE_scriptwork(L) && !luaE_hostcall(L)`: checks Luau frames and already-classified host C frames without walking the stack,
// preserving the exact short-circuit classification order when `cl->preload == 0`.
inline bool luaE_worklib_active(lua_State* L)
{
    if (L->global->workoff || !L->stack)
        return false;
    CallInfo* ci = L->ci;
    if (ci > L->base_ci && ttisfunction(ci->func))
    {
        Closure* cl = clvalue(ci->func);
        if (!cl->isC)
            return (cl->l.p->flags & LUAU_PROTO_WORK_EXEMPT) == 0;
        uint8_t kind = cl->preload;
        if (kind >= LUAE_HOSTCFUNCTION)
            return false;
        if (kind == 0)
        {
            if (!luaE_scriptframe_fast(L, ci - 1))
                return false;
            return luaE_cfunctionkind(cl) < LUAE_HOSTCFUNCTION;
        }
        --ci;
    }
    return luaE_scriptframe_fast(L, ci);
}
// Bit indices in global_State::workdirty, in strictly ascending lua_WorkCounters slot order so the stepping profiler
// visits dirty slots in the exact order its scalar scan did (identical floating-point summation).
enum
{
    LUA_WBIT_ALLOCATED = 0,
    LUA_WBIT_CCALLS,
    LUA_WBIT_TMCALLS,
    LUA_WBIT_HOSTOPS_BASE, // LUA_WORK_FIRSTSLOT..255 in ascending order
    LUA_WBIT_HOSTCALLS = LUA_WBIT_HOSTOPS_BASE + (256 - LUA_WORK_FIRSTSLOT),
    LUA_WBIT_OBJECTS,
    LUA_WBIT_STORED,
    LUA_WBIT_REHASHED,
    LUA_WBIT_HOSTNANOS,
    LUA_WBIT_MUTED,
    LUA_WBIT_VECTORMAGNITUDES,
    LUA_WBIT_VECTORUNITS,
    LUA_WBIT_VECTORMETHODS,
    LUA_WBIT_SLOWIMPORTS,
    LUA_WBIT_NUMTOSTR,
    LUA_WBIT_SORTCOMPARES,
    LUA_WBIT_SORTCALLS,
    LUA_WBIT_CREATEITEMS,
    LUA_WBIT_CLONEITEMS,
    LUA_WBIT_CONCATITEMS,
    LUA_WBIT_SPLITPARTS,
    LUA_WBIT_FORMATS,
    LUA_WBIT_FORMATSPECS,
    LUA_WBIT_NEWSTRINGS,
    LUA_WBIT_COLDTABLES,
    LUA_WBIT_COLDCLOSURES,
    LUA_WBIT_COLDPROTOS,
    LUA_WBIT_COLDCODE,
    LUA_WBIT_COUNT
};
static_assert(LUA_WBIT_COUNT <= 64, "workdirty bitmask must fit in uint64_t");

#define luaE_workbit(bit) (uint64_t(1) << (bit))
#define luaE_workhostopbit(slot) (uint64_t(1) << (LUA_WBIT_HOSTOPS_BASE + ((slot) - LUA_WORK_FIRSTSLOT)))
#define luaE_workmark(g, mask) ((g)->workdirty |= (mask))
#define luaE_workmarkbit(g, bit) ((g)->workdirty |= luaE_workbit(bit))
#define luaE_workmarkhostop(g, slot) ((g)->workdirty |= luaE_workhostopbit(slot))

// a script's call of the C closure `ccl` (classified by luaE_hostcall first): a C call (work.ccalls), or for an engine function the
// host serves the host call the host's own Luau that stood for it was (work.hostcalls)
#define luaE_workccall(L, ccl) \
    do \
    { \
        if ((ccl)->preload == LUAE_SERVEDCFUNCTION) \
        { \
            (L)->global->work.hostcalls++; \
            luaE_workmarkbit((L)->global, LUA_WBIT_HOSTCALLS); \
        } \
        else \
        { \
            (L)->global->work.ccalls++; \
            luaE_workmarkbit((L)->global, LUA_WBIT_CCALLS); \
        } \
    } while (0)

// counts `n` units of a library or engine function's work in the work counters' hostops slot `slot` (lua.h LUA_WORK_SCANNED and the
// rest) when a script's work asked for it
#define luaE_worklib(L, slot, n) \
    do \
    { \
        if (luaE_worklib_active(L)) \
        { \
            (L)->global->work.hostops[(slot)] += uint64_t(n); \
            luaE_workmarkhostop((L)->global, (slot)); \
        } \
    } while (0)
// an error thrown (luaD_throw) while a script's Luau is the innermost Luau frame (lua.h LUA_WORK_SCRIPTERRORS): a script's own
// error(), assert or failed instruction, and a library's, a datatype's or an engine call's error raised into it; not one thrown
// inside the host's own Luau (exempt), nor one while the counters are off
#define luaE_workerror(L, errcode) \
    do \
    { \
        if ((errcode) == LUA_ERRRUN && luaE_scriptframe((L), (L)->ci)) \
        { \
            (L)->global->work.hostops[LUA_WORK_SCRIPTERRORS]++; \
            luaE_workmarkhostop((L)->global, LUA_WORK_SCRIPTERRORS); \
        } \
    } while (0)
// a new buffer's bytes (lua.h LUA_WORK_BUFBYTES), and those past Luau's own pages again (LUA_WORK_BUFFRESH)
#define luaE_workbufnew(L, n) \
    do \
    { \
        if (luaE_worklib_active(L)) \
        { \
            size_t workbytes = size_t(n); \
            uint64_t bufdirty = luaE_workhostopbit(LUA_WORK_BUFBYTES); \
            (L)->global->work.hostops[LUA_WORK_BUFBYTES] += uint64_t(workbytes); \
            if (workbytes > 1024) \
            { \
                (L)->global->work.hostops[LUA_WORK_BUFFRESH] += uint64_t(workbytes); \
                bufdirty |= luaE_workhostopbit(LUA_WORK_BUFFRESH); \
            } \
            if (workbytes >= 65536) \
            { \
                (L)->global->work.hostops[LUA_WORK_LARGEBUFFER] += 1; \
                bufdirty |= luaE_workhostopbit(LUA_WORK_LARGEBUFFER); \
            } \
            luaE_workmark((L)->global, bufdirty); \
        } \
    } while (0)
// bytes a buffer copy, fill or string write moved (lua.h LUA_WORK_BUFBYTES), and those of a call over 64 KB again (LUA_WORK_BUFBIGCOPY)
#define luaE_workbufmove(L, n) \
    do \
    { \
        if (luaE_worklib_active(L)) \
        { \
            size_t workbytes = size_t(n); \
            uint64_t bufdirty = luaE_workhostopbit(LUA_WORK_BUFBYTES); \
            (L)->global->work.hostops[LUA_WORK_BUFBYTES] += uint64_t(workbytes); \
            if (workbytes > 65536) \
            { \
                (L)->global->work.hostops[LUA_WORK_BUFBIGCOPY] += uint64_t(workbytes); \
                bufdirty |= luaE_workhostopbit(LUA_WORK_BUFBIGCOPY); \
            } \
            if (workbytes > 1048576) \
            { \
                (L)->global->work.hostops[LUA_WORK_BUFDRAMCOPY] += uint64_t(workbytes); \
                bufdirty |= luaE_workhostopbit(LUA_WORK_BUFDRAMCOPY); \
            } \
            luaE_workmark((L)->global, bufdirty); \
        } \
    } while (0)

LUAI_FUNC lua_State* luaE_newthread(lua_State* L);
LUAI_FUNC void luaE_freethread(lua_State* L, lua_State* L1, struct lua_Page* page);
