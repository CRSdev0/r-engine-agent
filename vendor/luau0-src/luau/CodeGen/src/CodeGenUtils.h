// This file is part of the Luau programming language and is licensed under MIT License; see LICENSE.txt for details
#pragma once

#include "lobject.h"

namespace Luau
{
namespace CodeGen
{

bool forgLoopTableIter(lua_State* L, LuaTable* h, int index, TValue* ra);
bool forgLoopNodeIter(lua_State* L, LuaTable* h, int index, TValue* ra);
int forgLoopNonTableFallback(lua_State* L, int insnA, int aux);
bool forgLoopNonTableFallback_DEPRECATED(lua_State* L, int insnA, int aux);

void forgPrepXnextFallback(lua_State* L, TValue* ra, int pc);

// Returns null when a tagged canonical C function completed without a call frame.
Closure* callProlog(lua_State* L, TValue* ra, StkId argtop, int nresults);
void callEpilogC(lua_State* L, int nresults, int n);

Udata* newUserdata(lua_State* L, size_t s, int tag);
LuauVector* newVector(lua_State* L, double x, double y, double z);

void getImport(lua_State* L, StkId res, unsigned id, unsigned pc);
void coldBlockHit(lua_State* L, uint32_t startPc, uint32_t endPc, uint32_t blkIdx);
const TString* getTypeofNameStr(lua_State* L, const TValue* o);

void doArithAdd(lua_State* L, StkId ra, const TValue* rb, const TValue* rc);
void doArithSub(lua_State* L, StkId ra, const TValue* rb, const TValue* rc);
void doArithMul(lua_State* L, StkId ra, const TValue* rb, const TValue* rc);
void doArithDiv(lua_State* L, StkId ra, const TValue* rb, const TValue* rc);
void doArithIdiv(lua_State* L, StkId ra, const TValue* rb, const TValue* rc);
void doArithUnm(lua_State* L, StkId ra, const TValue* rb, const TValue* rc);
int equalVal(lua_State* L, const TValue* t1, const TValue* t2);

#define CALL_FALLBACK_YIELD 1

Closure* callFallback(lua_State* L, StkId ra, StkId argtop, int nresults);
Closure* callNamecall(lua_State* L, const Instruction* pc, StkId base, TValue* k);
int fastPcallSetup(lua_State* L, StkId ra, int pfid, int nparams, int nresults);

const Instruction* executeGETGLOBAL(lua_State* L, const Instruction* pc, StkId base, TValue* k);
const Instruction* executeSETGLOBAL(lua_State* L, const Instruction* pc, StkId base, TValue* k);
const Instruction* executeGETTABLEKS(lua_State* L, const Instruction* pc, StkId base, TValue* k);
const Instruction* executeSETTABLEKS(lua_State* L, const Instruction* pc, StkId base, TValue* k);
const Instruction* executeNAMECALL(lua_State* L, const Instruction* pc, StkId base, TValue* k);
const Instruction* executeSETLIST(lua_State* L, const Instruction* pc, StkId base, TValue* k);
const Instruction* executeFORGPREP(lua_State* L, const Instruction* pc, StkId base, TValue* k);
void executeGETVARARGSMultRet(lua_State* L, const Instruction* pc, StkId base, int rai);
void executeGETVARARGSConst(lua_State* L, StkId base, int rai, int b);
const Instruction* executeDUPCLOSURE(lua_State* L, const Instruction* pc, StkId base, TValue* k);
const Instruction* executePREPVARARGS(lua_State* L, const Instruction* pc, StkId base, TValue* k);
const Instruction* executeNEWCLASS(lua_State* L, const Instruction* pc, StkId base, TValue* k);
const Instruction* executeNEWCLASSMEMBER(lua_State* L, const Instruction* pc, StkId base, TValue* k);
const Instruction* executeGETPRIVATEFIELD(lua_State* L, const Instruction* pc, StkId base, TValue* k);
const Instruction* executeSETPRIVATEFIELD(lua_State* L, const Instruction* pc, StkId base, TValue* k);

void callAtomicGc(lua_State* L, void* callee, void* ctx, void* self, int resultReg);
int callAtomicGcGated(lua_State* L, void* callee, void* ctx, void* self, int resultReg);

} // namespace CodeGen
} // namespace Luau
