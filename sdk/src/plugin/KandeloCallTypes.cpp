// KandeloCallTypes: an out-of-tree LLVM pass plugin (clang -fpass-plugin),
// built and loaded by the Kandelo SDK for every C/C++ compile
// (crates/kandelo-cc/src/plugin.rs, docs/sdk-guide.md "Compiler facts").
//
// It gives wasm-fork-instrument source-level facts about calls without
// changing the code that ships (docs/plans/2026-10-02-fork-sinks.md), with
// two exceptions, made here because the plugin is in every compile:
//
// 0. Pipeline start: a three-parameter main(argc, argv, envp) gets the
//    __main_argc_argv entry that crt1 calls (MainEnvpPass). After step 1, a
//    call through a function pointer without a prototype passes only the
//    arguments the function takes (UnprototypedCallPass).
// 1. Pipeline start (before any optimization): clang has emitted CFI type
//    tests (-Xclang -fsanitize=cfi-icall plus -fwhole-program-vtables). For
//    every indirect call guarded by a test, attach the test's type id to the
//    call as metadata (!kandelo.icall / !kandelo.vcall), then delete the test
//    so the optimizer sees the same IR as an ordinary build. Metadata on
//    calls survives inlining and cloning.
// 2. Optimizer last (just before code generation): describe every remaining
//    call, every function's type ids, every vtable slot, constant and
//    pass-through call arguments, and which call sites stay reachable when
//    one integer parameter has a known value. The AST half
//    (KandeloFnCasts.cpp, same dylib and process) appends its lines.
//
// Output: the text below is carried by a Wasm custom section named
// `kandelo.calltypes` in the object file (through the WebAssembly backend's
// `wasm.custom_sections` named metadata). WHY a section and not a side file:
// the facts must travel with the object through static archives, copies and
// caches, and wasm-ld concatenates same-named custom sections of every
// linked object in input order, so a linked module carries the facts of
// exactly the code it contains. Every translation unit emits one, even if it
// holds only the header and M line, so a missing unit is distinguishable
// from an empty one. `-mllvm -kandelo-calltypes-out=<path>` also writes the
// same text to a file (debugging only).
// Chunks at least 1 MiB are stored losslessly as zlib frames: magic
// KCTZ\0\0\0\1, little-endian uint64 decoded and encoded sizes, then the
// compressed bytes. The instrumenter decodes each frame before reading the
// unchanged format-5 records; wasm-ld concatenates plain/framed chunks alike.
//
// Format (TSV, demangled names matching the wasm name section):
//   #kandelo-calltypes	5
//   M	module-id        the main source file, remapped by -ffile-prefix-map /
//        -fmacro-prefix-map like __FILE__ so objects stay path-independent
//   F	fn	nparams	linkage(E|I)	addr-taken(0|1)	mangled	linked
//        linked is present only in facts written at the link, for a function
//        link-time optimization renamed: its name in the linked module
//   T	fn	typeid                       function type id (offset 0 only);
//        an internal-linkage type id is `L:<module-id>:<n>`, n numbering the
//        module's distinct ids in first-use order
//   V	fn	classid	offset               vtable slot
//   C	fn	site	callee               direct call (aliases resolved)
//   S	fn	site	wasm-sig	icall	typeid
//   S	fn	site	wasm-sig	vcall	classid	offset
//   S	fn	site	wasm-sig	untyped
//   A	fn	site	arg	c	width	value   constant integer argument (unsigned)
//   A	fn	site	arg	p	param            argument is the caller's parameter
//   K	fn	param	width	value|*	sites   call sites reachable from entry
//        when the parameter equals value (`*` = equals none of the values
//        the function compares it with). Absent = every site reachable.
//   D	fn	nindirect	ncalls
//   R	registry	fn|*|?   a callback passed to a standard registration
//        API (* = not a known function, ? = the API's address escapes); a
//        third field is the function's linked name, as in F
//   R	registry	%N	mangled-fn   the enclosing function forwards its
//        parameter N to a registration API
//   X	fn	kind	detail   where an address-taken function's address goes:
//        field <struct>:<index> (stored into a struct field, or a struct
//        field of a global initializer), arg <callee>:<index>, ret,
//        global <name> (a non-struct global initializer), other
//   P	fn	param	kind	detail   the same for a pointer parameter's value
//   Y	fn	site	kind	detail   where an indirect call's callee was loaded
//        from: field <struct>:<index>, global <name>, arg <index>, other
//   O	global                         holds only already-installed handlers
// followed by the AST half's lines (see KandeloFnCasts.cpp).
// Sites number every non-intrinsic call in instruction order.
//
// Link-time optimization (-flto, -flto=thin). The compile writes bitcode, and
// the linker optimizes again and generates the code: it inlines calls across
// files, renames file-local functions and copies functions between modules.
// So the compile only prepares the facts (prepareForLink):
//   - each function it defines carries its name and unit (kandelo.source);
//   - internal type ids become their `L:<module-id>:<n>` strings, which stay
//     distinct when the linker merges modules;
//   - the lines about the source (flow facts, O, the AST half's) travel as
//     one chunk in the bitcode (kandelo.unit).
// wasm-ld then runs emitLinkFacts just before it generates code for a module
// (kandeloAddLinkFactsPass below; sdk/lld's patch calls it). It writes one
// chunk describing the calls and functions as they are then, and the source
// chunks of the units the module was made from. WHY not a section written at
// the compile: it would describe calls the linker then changes, and ThinLTO
// copies a module's named metadata into every module that imports from it, so
// a program's facts grew with the square of its file count.
//
// Wasm-ld runs ThinLTO modules on several threads of one process, so code
// that runs at the link must not use the compile's shared state below.
#include "llvm/Analysis/ConstantFolding.h"
#include "llvm/Demangle/Demangle.h"
#include "llvm/IR/CFG.h"
#include "llvm/IR/Constants.h"
#include "llvm/IR/IRBuilder.h"
#include "llvm/IR/InlineAsm.h"
#include "llvm/IR/InstIterator.h"
#include "llvm/IR/Instructions.h"
#include "llvm/IR/IntrinsicInst.h"
#include "llvm/IR/IntrinsicsWebAssembly.h"
#include "llvm/IR/MDBuilder.h"
#include "llvm/IR/LegacyPassManager.h"
#include "llvm/IR/Module.h"
#include "llvm/IR/ModuleSummaryIndex.h"
#include "llvm/IR/Operator.h"
#include "llvm/IR/PassManager.h"
#include "llvm/Pass.h"
#include "llvm/Passes/PassBuilder.h"
#include "llvm/Plugins/PassPlugin.h"
#include "llvm/Support/CommandLine.h"
#include "llvm/Support/Compression.h"
#include "llvm/Support/Endian.h"
#include "llvm/Support/FileSystem.h"
#include "llvm/Support/raw_ostream.h"
#include "llvm/Transforms/Utils/BasicBlockUtils.h"
#include <functional>
#include <map>
#include <set>
#include <tuple>

using namespace llvm;

// What the AST half (KandeloFnCasts.cpp, same dylib and process) tells this
// half about the unit being compiled. Defined here so that this half links
// without clang: Kandelo's own wasm-ld has it compiled in for emitLinkFacts.

// The AST half's lines.
std::string &kandeloAstFacts() {
  static std::string s;
  return s;
}

// The main file name remapped by the prefix maps (empty: no AST half ran).
std::string &kandeloModuleId() {
  static std::string s;
  return s;
}

// Applies the unit's prefix maps to a path (empty: it has none). The record
// names here come from clang's printed IR names, after their source locations
// have been rendered.
std::function<void(SmallVectorImpl<char> &)> &kandeloPathRemapper() {
  static std::function<void(SmallVectorImpl<char> &)> f;
  return f;
}

// A sanitizer other than the plugin's cfi-icall is enabled. True until a
// translation unit proves otherwise: TagPass removes cfi-icall's unused check
// data only when no other sanitizer could own it.
bool &kandeloOtherSanitizers() {
  static bool b = true;
  return b;
}

// Type ids of the function types whose calls through a pointer in this unit
// drop the arguments the function doesn't take: those without a prototype,
// and with -fkandelo-drop-extra-arguments every other C function type too. C
// mangles `int ()` differently from `int (void)`, so clang's CFI type id on a
// call says which it is (UnprototypedCallPass).
std::set<std::string> &kandeloUnprototypedCalls() {
  static std::set<std::string> s;
  return s;
}

std::string kandeloRemapIRRecordName(StringRef Name) {
  const auto &Remap = kandeloPathRemapper();
  if (!Remap) return Name.str();

  // A template specialization containing a lambda can print "(lambda at
  // file:line:column)" inside the IR struct name. Remap the filename without
  // merging lambdas from different locations.
  constexpr StringLiteral Marker = "(lambda at ";
  std::string Result;
  raw_string_ostream Out(Result);
  for (size_t MarkerPos = Name.find(Marker); MarkerPos != StringRef::npos;
       MarkerPos = Name.find(Marker)) {
    size_t FileStart = MarkerPos + Marker.size();
    Out << Name.take_front(FileStart);
    Name = Name.drop_front(FileStart);
    size_t Close = Name.find(')');
    for (; Close != StringRef::npos; Close = Name.find(')', Close + 1)) {
      StringRef Location = Name.take_front(Close);
      auto [FileAndLine, Column] = Location.rsplit(':');
      auto [File, Line] = FileAndLine.rsplit(':');
      unsigned Number;
      if (File.empty() || Line.getAsInteger(10, Number) || Column.getAsInteger(10, Number))
        continue;
      SmallString<256> Path(File);
      Remap(Path);
      Out << Path << Location.drop_front(File.size()) << ')';
      Name = Name.drop_front(Close + 1);
      break;
    }
    if (Close == StringRef::npos) break;
  }
  Out << Name;
  return Result;
}

static cl::opt<std::string> OutPath("kandelo-calltypes-out", cl::init(""),
                                    cl::desc("Also write the Kandelo call-type facts to this file (debugging)"));

static const char kSectionName[] = "kandelo.calltypes";
// Bitcode for link-time optimization (see the header): a function's source
// name and unit, and a module's source facts.
static const char kSourceName[] = "kandelo.source";
static const char kUnitName[] = "kandelo.unit";

namespace {

// The unit's identity in the facts: the remapped main file when the AST half
// ran (path-independent objects), else LLVM's module identifier.
std::string moduleId(const Module &M) {
  return kandeloModuleId().empty() ? M.getModuleIdentifier() : kandeloModuleId();
}

// One module's type ids as text. Distinct (internal-linkage) ids are unique
// per module and numbered in first-use order. WHY not the node's address: the
// facts are object-file bytes, and an address differs on every run.
class TypeIds {
public:
  explicit TypeIds(std::string Unit) : Unit(std::move(Unit)) {}
  std::string operator()(Metadata *MD) {
    if (auto *S = dyn_cast<MDString>(MD)) return S->getString().str();
    auto it = Local.try_emplace(MD, Local.size()).first;
    return "L:" + Unit + ":" + std::to_string(it->second);
  }

private:
  std::string Unit;
  std::map<const Metadata *, unsigned> Local;
};

// Values tested by llvm.type.test, through phi/select.
void testedTypes(Value *V, std::map<Value *, std::vector<Metadata *>> &tests,
                 std::vector<Metadata *> &out, bool &ok, int depth = 0) {
  if (!ok) return;
  auto it = tests.find(V);
  if (it != tests.end()) { out.insert(out.end(), it->second.begin(), it->second.end()); return; }
  if (depth < 8) {
    if (auto *P = dyn_cast<PHINode>(V)) {
      for (Value *in : P->incoming_values()) testedTypes(in, tests, out, ok, depth + 1);
      return;
    }
    if (auto *S = dyn_cast<SelectInst>(V)) {
      testedTypes(S->getTrueValue(), tests, out, ok, depth + 1);
      testedTypes(S->getFalseValue(), tests, out, ok, depth + 1);
      return;
    }
  }
  ok = false;
}

// The function a call targets directly, looking through aliases.
Function *directCallee(CallBase *CB) {
  if (Function *F = CB->getCalledFunction()) return F;
  Value *V = CB->getCalledOperand()->stripPointerCasts();
  if (auto *GA = dyn_cast<GlobalAlias>(V)) return dyn_cast_or_null<Function>(GA->getAliaseeObject());
  return dyn_cast<Function>(V);
}

// Opaque pointers have no bitcasts; strip address-space casts only. (LLVM's
// stripPointerCasts also strips all-zero GEPs, which would erase field 0.)
static Value *stripCastsOnly(Value *V) {
  while (auto *C = dyn_cast<AddrSpaceCastOperator>(V)) V = C->getOperand(0);
  return V;
}

// Struct field addressed by a pointer: "<struct>:<field>" or "".
std::string fieldOf(Value *P) {
  P = stripCastsOnly(P);
  auto *G = dyn_cast<GEPOperator>(P);
  if (!G) {
    if (auto *AI = dyn_cast<AllocaInst>(P); AI && AI->getAllocatedType()->isStructTy())
      return kandeloRemapIRRecordName(AI->getAllocatedType()->getStructName()) + ":0";
    if (auto *GV = dyn_cast<GlobalVariable>(P); GV && GV->getValueType()->isStructTy())
      return kandeloRemapIRRecordName(GV->getValueType()->getStructName()) + ":0";
    return "";
  }
  Type *T = G->getSourceElementType();
  // gep T, p, 0, i (, ...): the first struct level after the leading index.
  if (G->getNumIndices() >= 2 && T->isStructTy()) {
    if (auto *CI = dyn_cast<ConstantInt>(G->getOperand(2)))
      return kandeloRemapIRRecordName(T->getStructName()) + ":" + std::to_string(CI->getZExtValue());
  }
  return "";
}

// Pre-optimization IR keeps locals in allocas: look through one level of
// `store v, %local; ... load %local` to the stored value's origin.
Value *throughLocal(Value *V) {
  auto *L = dyn_cast<LoadInst>(stripCastsOnly(V));
  if (!L) return V;
  auto *AI = dyn_cast<AllocaInst>(stripCastsOnly(L->getPointerOperand()));
  if (!AI) return V;
  Value *Stored = nullptr;
  for (User *U : AI->users()) {
    if (auto *SI = dyn_cast<StoreInst>(U)) {
      if (stripCastsOnly(SI->getPointerOperand()) != AI) return V;
      if (Stored && Stored != SI->getValueOperand()) return V;
      Stored = SI->getValueOperand();
    }
  }
  return Stored ? Stored : V;
}

std::string loadOrigin(Value *C) {
  C = stripCastsOnly(throughLocal(C));
  auto *L = dyn_cast<LoadInst>(C);
  if (!L) return isa<Argument>(C) ? "arg\t" + std::to_string(cast<Argument>(C)->getArgNo()) : "other\t";
  Value *P = stripCastsOnly(throughLocal(L->getPointerOperand()));
  if (auto *GV = dyn_cast<GlobalVariable>(P)) return "global\t" + GV->getName().str();
  std::string f = fieldOf(P);
  if (!f.empty()) return "field\t" + f;
  return "other\t";
}

// Where each use of an address-taken function sends its address.
void addressRecords(Value &Root, const std::string &prefix, raw_ostream &os,
                    const std::function<std::string(StringRef)> &nm) {
  std::set<std::string> seen;
  std::set<Value *> visited;
  auto emit = [&](const std::string &kind, const std::string &detail) {
    std::string k = kind + "\t" + detail;
    if (seen.insert(k).second) os << prefix << k << "\n";
  };
  std::function<void(Value *, int)> walk = [&](Value *V, int depth) {
    if (!visited.insert(V).second) return;
    for (Use &U : V->uses()) {
      User *Us = U.getUser();
      if (auto *CB = dyn_cast<CallBase>(Us)) {
        if (CB->isCallee(&U)) continue;
        Function *Callee = directCallee(CB);
        if (!CB->isArgOperand(&U)) emit("other", "call-operand");
        else if (Callee) emit("arg", nm(Callee->getName()) + ":" + std::to_string(CB->getArgOperandNo(&U)));
        else emit("other", "indirect-call-arg");
      } else if (auto *SI = dyn_cast<StoreInst>(Us)) {
        if (SI->getValueOperand() != V) { emit("other", "store-address"); continue; }
        Value *Ptr = stripCastsOnly(SI->getPointerOperand());
        if (auto *AI = dyn_cast<AllocaInst>(Ptr); AI && !AI->getAllocatedType()->isStructTy() && depth < 6) {
          // A local variable: follow its loads.
          for (User *LU : AI->users())
            if (auto *LI = dyn_cast<LoadInst>(LU)) walk(LI, depth + 1);
          continue;
        }
        std::string f = fieldOf(SI->getPointerOperand());
        if (!f.empty()) emit("field", f);
        else if (auto *GV = dyn_cast<GlobalVariable>(stripCastsOnly(SI->getPointerOperand()))) emit("global", GV->getName().str());
        else emit("other", "store");
      } else if (isa<ReturnInst>(Us)) {
        emit("ret", "");
      } else if (isa<ICmpInst>(Us)) {
        continue;
      } else if (auto *CE = dyn_cast<ConstantExpr>(Us); CE && depth < 4 && CE->isCast()) {
        walk(CE, depth + 1);
      } else if ((isa<BitCastInst>(Us) || isa<PHINode>(Us) || isa<SelectInst>(Us)) && depth < 6) {
        walk(Us, depth + 1);
      } else if (auto *C = dyn_cast<Constant>(Us)) {
        // Part of a global initializer: find the struct and field.
        bool done = false;
        if (auto *CS = dyn_cast<ConstantStruct>(C)) {
          for (unsigned i = 0; i < CS->getNumOperands(); ++i)
            if (stripCastsOnly(CS->getOperand(i)) == stripCastsOnly(V)) {
              StructType *ST = CS->getType();
              emit("field", (ST->hasName() ? kandeloRemapIRRecordName(ST->getName()) : std::string("anon")) + ":" + std::to_string(i));
              done = true;
            }
        }
        if (!done) {
          if (isa<ConstantArray>(C) || isa<ConstantVector>(C)) {
            // An array element: classify by the arrays' users.
            if (depth < 4) walk(C, depth + 1); else emit("other", "array");
          } else if (auto *GV = dyn_cast<GlobalVariable>(C)) {
            emit("global", GV->getName().str());
          } else {
            emit("other", "constant");
          }
        }
      } else if (auto *GV = dyn_cast<GlobalVariable>(Us)) {
        emit("global", GV->getName().str());
      } else {
        emit("other", Us->getValueID() < Value::InstructionVal ? "value" : cast<Instruction>(Us)->getOpcodeName());
      }
    }
  };
  walk(&Root, 0);
}

// Flow facts gathered before optimization, written by EmitPass.
std::map<const Module *, std::string> &flowFacts() {
  static std::map<const Module *, std::string> m;
  return m;
}

// [SDK-WORKAROUND: envp-main] (docs/sdk-workarounds.md)
// A C program may define main with a third parameter, the environment, as
// macOS, Linux and the BSDs accept. On wasm32, clang gives main(void) and
// main(int, char **) the entry names crt1 calls (__main_void and
// __main_argc_argv), but a three-parameter main keeps the name main. crt1
// then reached libc's void-main adapter, which calls main with no
// arguments, and the program trapped on the signature mismatch. Define
// __main_argc_argv for such a main: call it with environ, the environment
// those systems pass. The definition is weak, so a program that supplies
// its own __main_argc_argv keeps it. It runs before TagPass, so the
// wrapper's calls get facts.
struct MainEnvpPass : PassInfoMixin<MainEnvpPass> {
  PreservedAnalyses run(Module &M, ModuleAnalysisManager &) {
    Function *Main = M.getFunction("main");
    if (!Main || Main->isDeclaration() || M.getFunction("__main_argc_argv"))
      return PreservedAnalyses::all();
    FunctionType *FT = Main->getFunctionType();
    if (FT->isVarArg() || FT->getNumParams() != 3 ||
        !FT->getReturnType()->isIntegerTy(32) ||
        !FT->getParamType(0)->isIntegerTy(32) ||
        !FT->getParamType(1)->isPointerTy() ||
        !FT->getParamType(2)->isPointerTy())
      return PreservedAnalyses::all();
    Type *I32 = FT->getReturnType();
    Type *Ptr = FT->getParamType(1);
    Function *Entry =
        Function::Create(FunctionType::get(I32, {I32, Ptr}, false),
                         GlobalValue::WeakAnyLinkage, "__main_argc_argv", M);
    // Compile it as main is compiled (target features, optimization level).
    for (const Attribute &A : Main->getAttributes().getFnAttrs())
      Entry->addFnAttr(A);
    Constant *Environ = M.getOrInsertGlobal("environ", Ptr);
    IRBuilder<> B(BasicBlock::Create(M.getContext(), "entry", Entry));
    Value *Env = B.CreateLoad(Ptr, Environ, "environ");
    Value *Ret = B.CreateCall(
        Main, {Entry->getArg(0), Entry->getArg(1), Env}, "status");
    B.CreateRet(Ret);
    return PreservedAnalyses::none();
  }
};

struct TagPass : PassInfoMixin<TagPass> {
  PreservedAnalyses run(Module &M, ModuleAnalysisManager &) {
    LLVMContext &Ctx = M.getContext();
    bool changed = false;
    {
      // Flow facts need struct-typed field addressing, which the optimizer
      // canonicalizes away: collect them now. Indirect calls carry their
      // callee's origin as metadata, which survives inlining.
      std::string buf;
      raw_string_ostream fo(buf);
      auto nm = [](StringRef n) { return demangle(n.str()); };
      for (Function &Fn : M) {
        if (Fn.isIntrinsic()) continue;
        bool taken = false;
        for (const Use &U : Fn.uses()) {
          auto *CB = dyn_cast<CallBase>(U.getUser());
          if (!(CB && CB->isCallee(&U))) { taken = true; break; }
        }
        if (taken) addressRecords(Fn, "X\t" + nm(Fn.getName()) + "\t", fo, nm);
        if (Fn.isDeclaration()) continue;
        for (Argument &A : Fn.args())
          if (A.getType()->isPointerTy())
            addressRecords(A, "P\t" + nm(Fn.getName()) + "\t" + std::to_string(A.getArgNo()) + "\t", fo, nm);
        for (Instruction &I : instructions(Fn)) {
          auto *CB = dyn_cast<CallBase>(&I);
          if (!CB || CB->getCalledFunction() || CB->isInlineAsm() || isa<IntrinsicInst>(CB)) continue;
          if (directCallee(CB)) continue;
          CB->setMetadata("kandelo.origin", MDNode::get(Ctx, {MDString::get(Ctx, loadOrigin(CB->getCalledOperand()))}));
          changed = true;
        }
      }
      flowFacts()[&M] = fo.str();
    }
    for (Function &F : M) {
      if (F.isDeclaration()) continue;
      std::map<Value *, std::vector<Metadata *>> tests;
      std::vector<CallInst *> dead;
      for (Instruction &I : instructions(F)) {
        auto *II = dyn_cast<IntrinsicInst>(&I);
        if (!II) continue;
        if (II->getIntrinsicID() == Intrinsic::type_test ||
            II->getIntrinsicID() == Intrinsic::public_type_test) {
          Value *P = II->getArgOperand(0)->stripPointerCasts();
          auto *MDV = cast<MetadataAsValue>(II->getArgOperand(1));
          tests[P].push_back(MDV->getMetadata());
          dead.push_back(II);
        }
      }
      if (dead.empty()) continue;
      for (Instruction &I : instructions(F)) {
        auto *CB = dyn_cast<CallBase>(&I);
        if (!CB || CB->getCalledFunction() || CB->isInlineAsm()) continue;
        Value *C = CB->getCalledOperand()->stripPointerCasts();
        std::vector<Metadata *> ts;
        bool ok = true;
        testedTypes(C, tests, ts, ok);
        if (ok && !ts.empty()) {
          std::vector<Metadata *> ops(ts.begin(), ts.end());
          CB->setMetadata("kandelo.icall", MDNode::get(Ctx, ops));
          continue;
        }
        // Virtual call: callee = load (gep vtable, K), vtable tested.
        auto *L = dyn_cast<LoadInst>(C);
        if (!L) continue;
        Value *Addr = L->getPointerOperand();
        int64_t K = 0;
        if (auto *G = dyn_cast<GEPOperator>(Addr)) {
          APInt Off(M.getDataLayout().getIndexTypeSizeInBits(G->getType()), 0);
          if (!G->accumulateConstantOffset(M.getDataLayout(), Off)) continue;
          K = Off.getSExtValue();
          Addr = G->getPointerOperand();
        }
        ts.clear(); ok = true;
        testedTypes(Addr->stripPointerCasts(), tests, ts, ok);
        if (!ok || ts.empty()) continue;
        std::vector<Metadata *> ops;
        for (Metadata *T : ts) {
          ops.push_back(T);
          ops.push_back(ConstantAsMetadata::get(ConstantInt::get(Type::getInt64Ty(Ctx), K)));
        }
        CB->setMetadata("kandelo.vcall", MDNode::get(Ctx, ops));
      }
      F.setMetadata("kandelo.hadtests", MDNode::get(Ctx, {}));
      // Delete the tests: the optimizer must see an ordinary build.
      std::vector<CondBrInst *> checks;
      for (CallInst *T : dead) {
        for (User *U : T->users())
          if (auto *BI = dyn_cast<CondBrInst>(U); BI && isTrapBlock(BI->getSuccessor(1)))
            checks.push_back(BI);
        T->replaceAllUsesWith(ConstantInt::getTrue(Ctx));
        T->eraseFromParent();
      }
      // A cfi-icall check is `br %test, %cont, %trap` with %cont split off
      // the call's block. Without optimization nothing folds it, so restore
      // the block clang emits without the check (code at -O0 would
      // otherwise keep the dead trap).
      for (CondBrInst *BI : checks) {
        BasicBlock *Cont = BI->getSuccessor(0), *Trap = BI->getSuccessor(1);
        Trap->removePredecessor(BI->getParent());
        UncondBrInst::Create(Cont, BI->getIterator());
        BI->eraseFromParent();
        if (pred_empty(Trap)) DeleteDeadBlock(Trap);
        MergeBlockIntoPredecessor(Cont);
      }
      changed = true;
    }
    // The checks' static data (source locations, type descriptors) is
    // emitted even in trap mode, where nothing references it; the optimizer
    // drops it, -O0 would ship it. Only when cfi-icall is the sole sanitizer:
    // another sanitizer's unused data is part of the ordinary build.
    if (!kandeloOtherSanitizers()) {
      for (GlobalVariable &G : make_early_inc_range(M.globals())) {
        if (!G.hasPrivateLinkage() || !G.isConstant()) continue;
        G.removeDeadConstantUsers(); // the check's unused source-location struct
        if (!G.use_empty()) continue;
        auto *ST = dyn_cast<StructType>(G.getValueType());
        bool descriptor = !G.hasName() && ST && ST->getNumElements() == 3 && ST->getElementType(0)->isIntegerTy(16) &&
                          ST->getElementType(1)->isIntegerTy(16) && ST->getElementType(2)->isArrayTy();
        if (G.getName().starts_with(".src") || descriptor) {
          G.eraseFromParent();
          changed = true;
        }
      }
    }
    return changed ? PreservedAnalyses::none() : PreservedAnalyses::all();
  }

  // clang's trap-mode check failure block: a trap intrinsic, then unreachable.
  static bool isTrapBlock(BasicBlock *B) {
    auto *II = dyn_cast<IntrinsicInst>(&B->front());
    return II && (II->getIntrinsicID() == Intrinsic::ubsantrap || II->getIntrinsicID() == Intrinsic::trap) &&
           isa<UnreachableInst>(II->getNextNode());
  }
};

// [SDK-WORKAROUND: unprototyped-call] (docs/sdk-workarounds.md)
// A C call through a function pointer whose type has no prototype,
// `int (*f)()`, may pass more arguments than the function takes, or expect a
// result the function does not return and ignore it. C leaves that undefined.
// On macOS, Linux and the BSDs the usual calling conventions run it: the
// function never sees the extra arguments. Older C programs rely on it, such
// as bash's cleanup list. A WebAssembly call_indirect traps instead, because
// it checks the function's exact type.
//
// This pass gives such a call that behaviour. The call first tests whether
// the function has the type the call uses, and calls it as before. Otherwise
// it looks for a function that takes a shorter prefix of the arguments and,
// if the result is ignored, returns any type. If none matches, the original
// call runs and traps: a missing argument, an argument of another type or a
// result the function never returns is garbage elsewhere.
//
// WHY the call and not the place that converts the function's address: only
// the call knows its arguments, and a wrapper would give the function a
// second address, which programs compare. WHY only unprototyped types: C
// checks the arguments of every other call, so only these can disagree
// without a cast that names the wrong type (KandeloFnCasts.cpp warns about
// those). Every other call is unchanged. C23 and C++ have no such types.
// [SDK-WORKAROUND: extra-arguments] (docs/sdk-workarounds.md)
// A project built on such casts, as GLib is, asks for the same treatment of
// its prototyped calls with -fkandelo-drop-extra-arguments.
//
// The test is Wasm GC's ref.test on the table entry, so an object with such
// a call needs that feature.
struct UnprototypedCallPass : PassInfoMixin<UnprototypedCallPass> {
  // One dispatcher for each type, origin and use of the result.
  using Key = std::tuple<FunctionType *, void *, MDNode *, MDNode *, bool>;

  PreservedAnalyses run(Module &M, ModuleAnalysisManager &) {
    std::vector<CallBase *> calls;
    for (Function &F : M)
      for (Instruction &I : instructions(F))
        if (auto *CB = dyn_cast<CallBase>(&I); CB && eligible(*CB)) calls.push_back(CB);
    std::map<Key, Function *> dispatchers;
    bool changed = false;
    for (CallBase *CB : calls) {
      Key K{CB->getFunctionType(), CB->getAttributes().getRawPointer(), CB->getMetadata("kandelo.icall"),
            calleeOrigin(*CB), CB->use_empty()};
      auto [It, Inserted] = dispatchers.try_emplace(K, nullptr);
      if (Inserted) It->second = dispatcher(*CB, std::get<3>(K));
      if (!It->second) continue;
      redirect(CB, It->second);
      changed = true;
    }
    if (!changed) return PreservedAnalyses::all();
    // The backend compiles a module with the union of its functions'
    // features. Naming the feature everywhere keeps the dispatchers and
    // their callers inlinable into each other.
    for (Function &F : M) {
      if (F.isDeclaration()) continue;
      StringRef Features = F.getFnAttribute("target-features").getValueAsString();
      if (("," + Features + ",").str().find(",+gc,") != std::string::npos) continue;
      F.addFnAttr("target-features", Features.empty() ? "+gc" : (Features + ",+gc").str());
    }
    return PreservedAnalyses::none();
  }

private:
  static bool eligible(const CallBase &CB) {
    MDNode *Types = CB.getMetadata("kandelo.icall");
    if (!Types || Types->getNumOperands() != 1) return false;
    auto *Id = dyn_cast<MDString>(Types->getOperand(0));
    if (!Id || !kandeloUnprototypedCalls().count(Id->getString().str())) return false;
    return (isa<CallInst>(CB) || isa<InvokeInst>(CB)) && !CB.isMustTailCall() && !CB.hasOperandBundles() &&
           !CB.getFunctionType()->isVarArg() && CB.getCallingConv() == CallingConv::C;
  }

  // Where the function came from. A parameter number names the caller's
  // parameter, which means nothing inside the dispatcher.
  static MDNode *calleeOrigin(const CallBase &CB) {
    MDNode *Origin = CB.getMetadata("kandelo.origin");
    if (!Origin || !cast<MDString>(Origin->getOperand(0))->getString().starts_with("arg\t")) return Origin;
    LLVMContext &Ctx = CB.getContext();
    return MDNode::get(Ctx, {MDString::get(Ctx, "other\t")});
  }

  // The Wasm values a parameter or result of type T becomes, as clang's
  // __builtin_wasm_test_function_pointer_signature describes them.
  static bool wasmTypes(Type *T, const DataLayout &DL, SmallVectorImpl<Type *> &Out) {
    LLVMContext &Ctx = T->getContext();
    if (T->isVoidTy()) return true;
    if (T->isPointerTy() || T->isFloatTy() || T->isDoubleTy()) Out.push_back(T);
    else if (T->isFP128Ty()) Out.append(2, Type::getInt64Ty(Ctx));
    else if (T->isIntegerTy() && T->getIntegerBitWidth() <= 32) Out.push_back(Type::getInt32Ty(Ctx));
    else if (T->isIntegerTy() && T->getIntegerBitWidth() <= 128)
      Out.append((T->getIntegerBitWidth() + 63) / 64, Type::getInt64Ty(Ctx));
    else if (T->isVectorTy() && DL.getTypeSizeInBits(T) == 128) Out.push_back(T);
    else return false;
    return true;
  }

  static std::string valueName(Type *V, const DataLayout &DL) {
    if (V->isFloatTy()) return "f32";
    if (V->isDoubleTy()) return "f64";
    if (V->isVectorTy()) return "v128";
    return DL.getTypeSizeInBits(V) == 64 ? "i64" : "i32";
  }

  // Does the function at FP have this type?
  static Value *hasType(IRBuilder<> &B, Value *FP, FunctionType *T) {
    const DataLayout &DL = B.GetInsertBlock()->getModule()->getDataLayout();
    SmallVector<Type *, 8> Types;
    wasmTypes(T->getReturnType(), DL, Types);
    // [RUNTIME-WORKAROUND: LLVM-WASM64-REF-TEST-NARROWS-INDEX] The intrinsic
    // reads the table with an i32 index, which a wasm64 module's table
    // rejects. Write the same instructions out for wasm64.
    if (DL.getPointerSizeInBits() == 64) {
      std::string Text = "local.get $1\n\ttable.get __indirect_function_table\n\tref.test (";
      size_t Results = Types.size();
      for (Type *P : T->params()) wasmTypes(P, DL, Types);
      auto list = [&](size_t From, size_t To) {
        for (size_t i = From; i < To; ++i) Text += (i == From ? "" : ", ") + valueName(Types[i], DL);
      };
      list(Results, Types.size());
      Text += ") -> (";
      list(0, Results);
      Text += ")\n\tlocal.set $0";
      auto *Asm = InlineAsm::get(FunctionType::get(B.getInt32Ty(), {FP->getType()}, false), Text, "=r,r", false);
      CallInst *Is = B.CreateCall(Asm, {FP});
      Is->setDoesNotThrow();
      return B.CreateICmpNE(Is, B.getInt32(0));
    }
    // The intrinsic's convention: results, a token, then parameters.
    Types.push_back(Type::getTokenTy(B.getContext()));
    for (Type *P : T->params()) wasmTypes(P, DL, Types);
    SmallVector<Value *, 8> Args{FP};
    for (Type *P : Types) Args.push_back(PoisonValue::get(P));
    Value *Is = B.CreateIntrinsic(Intrinsic::wasm_ref_test_func, {}, Args);
    return B.CreateICmpNE(Is, B.getInt32(0));
  }

  // Names the dispatcher by the call's Wasm type: ".ii.l" takes two i32 and
  // returns i64, ".i.x" ignores its result. WHY: fork analysis joins facts to
  // functions by name, and the internal functions of two units that share a
  // name share their facts. Equal names now mean equal bodies.
  static std::string suffix(const CallBase &CB) {
    const DataLayout &DL = CB.getModule()->getDataLayout();
    FunctionType *T = CB.getFunctionType();
    std::string s = ".";
    auto add = [&](Type *P) {
      SmallVector<Type *, 2> Values;
      wasmTypes(P, DL, Values);
      for (Type *V : Values) {
        std::string Name = valueName(V, DL);
        s += Name == "i64" ? 'l' : Name == "f64" ? 'd' : Name[0];
      }
    };
    for (Type *P : T->params()) add(P);
    s += ".";
    if (CB.use_empty()) s += "x";
    else add(T->getReturnType());
    return s;
  }

  static Function *create(const CallBase &CB, const Twine &Name) {
    FunctionType *T = CB.getFunctionType();
    SmallVector<Type *, 8> Params(T->params());
    Params.push_back(CB.getCalledOperand()->getType());
    // Last, so the call's parameter attributes keep their positions.
    Function *D = Function::Create(FunctionType::get(T->getReturnType(), Params, false), GlobalValue::InternalLinkage,
                                   Name, const_cast<Module *>(CB.getModule()));
    LLVMContext &Ctx = CB.getContext();
    SmallVector<AttributeSet, 8> ParamAttrs;
    for (unsigned i = 0; i < T->getNumParams(); ++i) ParamAttrs.push_back(CB.getAttributes().getParamAttrs(i));
    D->setAttributes(AttributeList::get(Ctx, {}, CB.getAttributes().getRetAttrs(), ParamAttrs));
    // Compile it as the caller is compiled, without what describes the
    // caller's own behaviour or its exports.
    const Function &Caller = *CB.getFunction();
    for (const char *A : {"target-cpu", "tune-cpu", "target-features", "frame-pointer", "no-trapping-math",
                          "stack-protector-buffer-size"})
      if (Caller.hasFnAttribute(A)) D->addFnAttr(Caller.getFnAttribute(A));
    for (Attribute::AttrKind A : {Attribute::NoRedZone, Attribute::OptimizeForSize, Attribute::MinSize})
      if (Caller.hasFnAttribute(A)) D->addFnAttr(A);
    D->setDSOLocal(true);
    return D;
  }

  // Call FP as T with the first arguments of D, and return its result if D
  // returns that type.
  static void callAs(IRBuilder<> &B, Function *D, const CallBase &CB, MDNode *Origin, FunctionType *T) {
    SmallVector<Value *, 8> Args;
    SmallVector<AttributeSet, 8> ParamAttrs;
    for (unsigned i = 0; i < T->getNumParams(); ++i) {
      Args.push_back(D->getArg(i));
      ParamAttrs.push_back(CB.getAttributes().getParamAttrs(i));
    }
    bool same = T->getReturnType() == D->getReturnType();
    CallInst *Call = B.CreateCall(T, D->getArg(D->arg_size() - 1), Args);
    Call->setAttributes(AttributeList::get(CB.getContext(), CB.getAttributes().getFnAttrs(),
                                           same ? CB.getAttributes().getRetAttrs() : AttributeSet(), ParamAttrs));
    Call->setMetadata("kandelo.icall", CB.getMetadata("kandelo.icall"));
    Call->setMetadata("kandelo.origin", Origin);
    if (D->getReturnType()->isVoidTy()) B.CreateRetVoid();
    else B.CreateRet(same ? cast<Value>(Call) : PoisonValue::get(D->getReturnType()));
  }

  static Function *dispatcher(const CallBase &CB, MDNode *Origin) {
    FunctionType *T = CB.getFunctionType();
    LLVMContext &Ctx = CB.getContext();
    const DataLayout &DL = CB.getModule()->getDataLayout();
    SmallVector<Type *, 8> Exact;
    if (!wasmTypes(T->getReturnType(), DL, Exact)) return nullptr;
    size_t ExactResults = Exact.size();
    for (Type *P : T->params())
      if (!wasmTypes(P, DL, Exact)) return nullptr;

    // Shorter prefixes first by length, and for an ignored result every type
    // a function can return. The hidden parameter for a returned structure
    // is not an argument of the C call: keep it.
    bool sret = T->getNumParams() && CB.paramHasAttr(0, Attribute::StructRet);
    SmallVector<Type *, 6> Results{T->getReturnType()};
    if (CB.use_empty() && !sret)
      for (Type *R : std::initializer_list<Type *>{Type::getVoidTy(Ctx), Type::getInt32Ty(Ctx), Type::getInt64Ty(Ctx),
                                                   Type::getFloatTy(Ctx), Type::getDoubleTy(Ctx)}) {
        SmallVector<Type *, 2> A, E(Exact.begin(), Exact.begin() + ExactResults);
        wasmTypes(R, DL, A);
        for (Type *&X : E)
          if (X->isPointerTy()) X = DL.getIntPtrType(Ctx);
        if (A != E) Results.push_back(R);
      }
    SmallVector<FunctionType *, 16> Others;
    for (int n = T->getNumParams(); n >= (sret ? 1 : 0); --n)
      for (Type *R : Results)
        if (n != static_cast<int>(T->getNumParams()) || R != T->getReturnType())
          Others.push_back(FunctionType::get(R, T->params().take_front(n), false));
    if (Others.empty()) return nullptr;

    // The rare path is a function of its own, so that the common one, a test
    // and the call, can be inlined.
    Function *Slow = create(CB, "__kandelo_call_dropping_arguments" + suffix(CB));
    Slow->addFnAttr(Attribute::Cold);
    Slow->addFnAttr(Attribute::NoInline);
    IRBuilder<> B(BasicBlock::Create(Ctx, "entry", Slow));
    for (FunctionType *O : Others) {
      BasicBlock *Match = BasicBlock::Create(Ctx, "match", Slow), *Next = BasicBlock::Create(Ctx, "next", Slow);
      B.CreateCondBr(hasType(B, Slow->getArg(Slow->arg_size() - 1), O), Match, Next);
      B.SetInsertPoint(Match);
      callAs(B, Slow, CB, Origin, O);
      B.SetInsertPoint(Next);
    }
    callAs(B, Slow, CB, Origin, T); // no match: trap as any other call does

    Function *Fast = create(CB, "__kandelo_unprototyped_call" + suffix(CB));
    BasicBlock *Entry = BasicBlock::Create(Ctx, "entry", Fast), *Match = BasicBlock::Create(Ctx, "match", Fast),
               *Other = BasicBlock::Create(Ctx, "other", Fast);
    B.SetInsertPoint(Entry);
    B.CreateCondBr(hasType(B, Fast->getArg(Fast->arg_size() - 1), T), Match, Other,
                   MDBuilder(Ctx).createLikelyBranchWeights());
    B.SetInsertPoint(Match);
    callAs(B, Fast, CB, Origin, T);
    B.SetInsertPoint(Other);
    SmallVector<Value *, 8> Args;
    for (Argument &A : Fast->args()) Args.push_back(&A);
    CallInst *Rare = B.CreateCall(Slow, Args);
    Rare->setAttributes(AttributeList::get(Ctx, {}, Slow->getAttributes().getRetAttrs(), paramAttrs(CB)));
    if (T->getReturnType()->isVoidTy()) B.CreateRetVoid();
    else B.CreateRet(Rare);
    return Fast;
  }

  static SmallVector<AttributeSet, 8> paramAttrs(const CallBase &CB) {
    SmallVector<AttributeSet, 8> Out;
    for (unsigned i = 0; i < CB.arg_size(); ++i) Out.push_back(CB.getAttributes().getParamAttrs(i));
    return Out;
  }

  static void redirect(CallBase *CB, Function *D) {
    SmallVector<Value *, 8> Args(CB->args());
    Args.push_back(CB->getCalledOperand());
    CallBase *New;
    if (auto *I = dyn_cast<InvokeInst>(CB))
      New = InvokeInst::Create(D, I->getNormalDest(), I->getUnwindDest(), Args, "", CB->getIterator());
    else
      New = CallInst::Create(D, Args, "", CB->getIterator());
    New->setAttributes(AttributeList::get(CB->getContext(), CB->getAttributes().getFnAttrs(),
                                          CB->getAttributes().getRetAttrs(), paramAttrs(*CB)));
    New->setDebugLoc(CB->getDebugLoc());
    New->takeName(CB);
    CB->replaceAllUsesWith(New);
    CB->eraseFromParent();
  }
};

std::string wasmVal(Type *T, const DataLayout &DL, bool &ok) {
  if (T->isPointerTy()) return DL.getPointerSizeInBits() == 64 ? "i64" : "i32";
  if (T->isIntegerTy()) {
    unsigned w = T->getIntegerBitWidth();
    if (w <= 32) return "i32";
    if (w == 64) return "i64";
    if (w == 128) return "i64,i64";
  }
  if (T->isFloatTy()) return "f32";
  if (T->isDoubleTy()) return "f64";
  if (T->isVectorTy() && DL.getTypeSizeInBits(T) == 128) return "v128";
  ok = false;
  return "?";
}

std::string wasmSig(FunctionType *FT, const DataLayout &DL) {
  bool ok = true;
  std::string p;
  for (Type *T : FT->params()) {
    if (!p.empty()) p += ",";
    p += wasmVal(T, DL, ok);
  }
  if (FT->isVarArg()) { if (!p.empty()) p += ","; p += DL.getPointerSizeInBits() == 64 ? "i64" : "i32"; }
  std::string r = FT->getReturnType()->isVoidTy() ? "" : wasmVal(FT->getReturnType(), DL, ok);
  return ok ? p + "->" + r : "?";
}

// Standard callback-registration APIs: (callee symbol, argument, registry).
// libc/libc++ later call these callbacks through generic dispatch sites; the
// analysis lets those sites reach only registered functions.
struct RegistryArg { const char *callee; unsigned arg; const char *registry; };
const RegistryArg kRegistries[] = {
    {"pthread_key_create", 1, "tsd"}, {"__pthread_key_create", 1, "tsd"},
    {"atexit", 0, "exit"}, {"__cxa_atexit", 0, "exit"}, {"at_quick_exit", 0, "exit"},
    {"__cxa_thread_atexit", 0, "exit"}, {"__cxa_thread_atexit_impl", 0, "exit"},
    {"pthread_once", 1, "once"}, {"__pthread_once", 1, "once"}, {"call_once", 1, "once"},
    {"pthread_create", 2, "thread"}, {"__pthread_create", 2, "thread"}, {"thrd_create", 1, "thread"},
    {"qsort", 3, "cmp"}, {"qsort_r", 3, "cmp"}, {"__qsort_r", 3, "cmp"}, {"bsearch", 4, "cmp"},
    {"_pthread_cleanup_push", 1, "cleanup"},
    {"pthread_atfork", 0, "atfork"}, {"pthread_atfork", 1, "atfork"}, {"pthread_atfork", 2, "atfork"},
    {"signal", 1, "signal"}, {"bsd_signal", 1, "signal"}, {"sigset", 1, "signal"},
    {"_ZSt13set_terminatePFvvE", 0, "terminate"},
    {"_ZSt14set_unexpectedPFvvE", 0, "unexpected"},
    {"_ZSt15set_new_handlerPFvvE", 0, "new_handler"},
    {"__synccall", 0, "synccall"},
};

// sigaction-style APIs: (callee, act argument, old argument).
struct SigactionApi { const char *callee; unsigned act; unsigned old; };
const SigactionApi kSigaction[] = {
    {"sigaction", 1, 2}, {"__sigaction", 1, 2}, {"__libc_sigaction", 1, 2},
};


// Short description of how an untyped callee value was produced.
std::string describe(Value *V, int depth = 0) {
  V = V->stripPointerCasts();
  std::string s;
  raw_string_ostream os(s);
  if (auto *I = dyn_cast<Instruction>(V)) {
    os << I->getOpcodeName();
    if (auto *L = dyn_cast<LoadInst>(I)) {
      Value *P = L->getPointerOperand()->stripPointerCasts();
      if (auto *G = dyn_cast<GlobalValue>(P)) os << "@" << demangle(G->getName().str());
      else if (depth < 2) os << "(" << describe(P, depth + 1) << ")";
    } else if (auto *G = dyn_cast<GetElementPtrInst>(I)) {
      os << "<" << *G->getSourceElementType() << ">";
      if (depth < 2) os << "(" << describe(G->getPointerOperand(), depth + 1) << ")";
    } else if (auto *C = dyn_cast<CallBase>(I)) {
      if (Function *F = C->getCalledFunction()) os << "@" << demangle(F->getName().str());
    }
  } else if (isa<Argument>(V)) {
    os << "arg";
  } else if (auto *G = dyn_cast<GlobalValue>(V)) {
    os << "@" << demangle(G->getName().str());
  } else {
    os << "value";
  }
  std::string r = os.str();
  for (char &c : r) if (c == '\t' || c == '\n') c = ' ';
  return r.size() > 200 ? r.substr(0, 200) : r;
}

bool isSite(Instruction &I) {
  auto *CB = dyn_cast<CallBase>(&I);
  if (!CB || CB->isInlineAsm() || isa<IntrinsicInst>(CB)) return false;
  return true;
}

// Cast chains from a parameter to a compared value.
struct Use1 { Value *V; bool injective; };

void castUses(Value *P, bool injective, int depth, std::vector<Use1> &out) {
  out.push_back({P, injective});
  if (depth >= 3) return;
  for (User *U : P->users()) {
    auto *CI = dyn_cast<CastInst>(U);
    if (!CI || !CI->getType()->isIntegerTy()) continue;
    if (isa<ZExtInst>(CI) || isa<SExtInst>(CI)) castUses(CI, injective, depth + 1, out);
    else if (isa<TruncInst>(CI)) castUses(CI, false, depth + 1, out);
  }
}

// Evaluate V with the parameter fixed, folding only pure integer operations.
// Returns null when the value is not a known constant.
Constant *evalWith(Value *V, Argument *P, Constant *PV, const DataLayout &DL,
                   std::map<Value *, Constant *> &memo, int depth = 0) {
  if (V == P) return PV;
  if (auto *C = dyn_cast<Constant>(V)) return isa<ConstantExpr>(C) ? nullptr : C;
  auto it = memo.find(V);
  if (it != memo.end()) return it->second;
  Constant *R = nullptr;
  auto *I = dyn_cast<Instruction>(V);
  if (I && depth < 16 && !I->mayReadOrWriteMemory() && !isa<PHINode>(I) && !isa<CallBase>(I) &&
      (isa<CastInst>(I) || isa<BinaryOperator>(I) || isa<CmpInst>(I) || isa<SelectInst>(I)) &&
      I->getType()->isIntegerTy()) {
    SmallVector<Constant *, 4> ops;
    bool all = true;
    for (Value *O : I->operands()) {
      Constant *C = evalWith(O, P, PV, DL, memo, depth + 1);
      if (!C) { all = false; break; }
      ops.push_back(C);
    }
    if (all) R = ConstantFoldInstOperands(I, ops, DL);
    if (R && !isa<ConstantInt>(R)) R = nullptr;
  }
  memo[V] = R;
  return R;
}

// Blocks reachable from entry with parameter P == PV (PV null: P equals
// none of the values in `cands`; only injective eq/ne/switch tests fold).
std::set<BasicBlock *> reachable(Function &F, Argument *P, Constant *PV,
                                 const std::set<Value *> &injectiveUses,
                                 const std::set<uint64_t> &cands, const DataLayout &DL) {
  std::map<Value *, Constant *> memo;
  std::set<BasicBlock *> seen;
  std::vector<BasicBlock *> work{&F.getEntryBlock()};
  // For the `*` case: V is an injective (zext/sext) chain of P, so V == K
  // only if P == trunc(K). Every such trunc(K) is a candidate, and in this
  // case P equals no candidate, so V differs from K.
  auto starDiffers = [&](Value *V, ConstantInt *K) -> bool {
    if (PV || !injectiveUses.count(V)) return false;
    unsigned w = P->getType()->getIntegerBitWidth();
    if (K->getBitWidth() < w) return false;
    return cands.count(K->getValue().trunc(w).getZExtValue()) != 0;
  };
  while (!work.empty()) {
    BasicBlock *B = work.back();
    work.pop_back();
    if (!seen.insert(B).second) continue;
    Instruction *T = B->getTerminator();
    if (!T) continue;
    if (auto *Br = dyn_cast<CondBrInst>(T)) {
      Value *C = Br->getCondition();
      if (PV) {
        if (auto *K = dyn_cast_or_null<ConstantInt>(evalWith(C, P, PV, DL, memo))) {
          work.push_back(Br->getSuccessor(K->isOne() ? 0 : 1));
          continue;
        }
      } else if (auto *IC = dyn_cast<ICmpInst>(C); IC && IC->isEquality()) {
        auto *K = dyn_cast<ConstantInt>(IC->getOperand(1));
        if (K && starDiffers(IC->getOperand(0), K)) {
          bool eq = IC->getPredicate() == ICmpInst::ICMP_EQ;
          work.push_back(Br->getSuccessor(eq ? 1 : 0));
          continue;
        }
      }
    } else if (auto *Sw = dyn_cast<SwitchInst>(T)) {
      if (PV) {
        if (auto *K = dyn_cast_or_null<ConstantInt>(evalWith(Sw->getCondition(), P, PV, DL, memo))) {
          work.push_back(Sw->findCaseValue(K)->getCaseSuccessor());
          continue;
        }
      } else if (injectiveUses.count(Sw->getCondition())) {
        bool all = true;
        for (auto &Case : Sw->cases()) all &= starDiffers(Sw->getCondition(), Case.getCaseValue());
        if (all) { work.push_back(Sw->getDefaultDest()); continue; }
      }
    }
    for (BasicBlock *S : successors(B)) work.push_back(S);
  }
  return seen;
}

// A file-local `struct sigaction` global written only by sigaction() as its
// `old` argument (forkfd's old_sigaction): it can only ever hold a handler
// that was already installed (or SIG_DFL/SIG_IGN). Calling through it, or
// passing it back as `act` to restore it, installs nothing new.
bool oldactOnly(GlobalVariable *GV) {
  if (!GV->hasLocalLinkage() || GV->isConstant()) return false;
  bool asOld = false;
  std::function<bool(Value *, int)> ok = [&](Value *P, int depth) -> bool {
    for (User *U : P->users()) {
      if (isa<LoadInst>(U) || isa<ICmpInst>(U)) continue;
      if (auto *G = dyn_cast<GEPOperator>(U)) {
        if (depth > 4 || !ok(G, depth + 1)) return false;
        continue;
      }
      if (auto *CB = dyn_cast<CallBase>(U)) {
        Function *C = directCallee(CB);
        bool hit = false;
        for (const SigactionApi &SA : kSigaction) {
          if (!C || C->getName() != SA.callee) continue;
          for (unsigned a = 0; a < CB->arg_size(); ++a) {
            if (CB->getArgOperand(a)->stripPointerCasts() != P) continue;
            if (a == SA.old) { asOld = true; hit = true; }
            else if (a == SA.act) hit = true;
          }
        }
        if (hit) continue;
      }
      return false;
    }
    return true;
  };
  return ok(GV, 0) && asOld;
}

// The handler (offset 0) of a constant `struct sigaction` initializer.
Value *initHandler(Constant *C) {
  while (C && (isa<ConstantStruct>(C) || isa<ConstantArray>(C)) && C->getNumOperands())
    C = cast<Constant>(C->getOperand(0));
  return C ? C->stripPointerCasts() : nullptr;
}

// sigaction(sig, act, old): record the handlers stored into *act.
void sigactionRecords(Value *Act, Function &F, raw_ostream &os, const std::function<std::string(const Function &)> &nm) {
  Act = Act->stripPointerCasts();
  if (isa<ConstantPointerNull>(Act)) return;
  // A forwarder (musl's own sigaction layers) passes its caller's struct.
  if (auto *A = dyn_cast<Argument>(Act); A && A->getParent() == &F) {
    StringRef n = F.getName();
    if (n == "sigaction" || n == "__sigaction" || n == "__libc_sigaction") return;
    os << "R\tsignal\t*\n";
    return;
  }
  if (auto *GV = dyn_cast<GlobalVariable>(Act)) {
    if (oldactOnly(GV)) return; // restoring an already-installed handler
    if (GV->hasInitializer())
      if (auto *CS = dyn_cast<ConstantStruct>(GV->getInitializer()))
        if (CS->getNumOperands() && isa<Function>(CS->getOperand(0)->stripPointerCasts()))
          os << "R\tsignal\t" << nm(*cast<Function>(CS->getOperand(0)->stripPointerCasts())) << "\n";
    if (!GV->isConstant()) os << "R\tsignal\t*\n";
    return;
  }
  if (!isa<AllocaInst>(Act)) { os << "R\tsignal\t*\n"; return; }
  // Stores into the alloca at offset 0 (the handler union).
  bool any = false;
  std::function<void(Value *, int64_t, int)> walk = [&](Value *P, int64_t off, int depth) {
    for (User *U : P->users()) {
      if (auto *SI = dyn_cast<StoreInst>(U)) {
        if (SI->getPointerOperand() != P) { os << "R\tsignal\t*\n"; continue; }
        if (off != 0) continue;
        Value *V = SI->getValueOperand()->stripPointerCasts();
        if (!V->getType()->isPointerTy() && !V->getType()->isIntegerTy(32)) continue;
        if (auto *Fn = dyn_cast<Function>(V)) { os << "R\tsignal\t" << nm(*Fn) << "\n"; any = true; }
        else if (isa<Constant>(V) && !isa<GlobalValue>(V)) continue;
        else if (auto *A = dyn_cast<Argument>(V); A && A->getParent() == &F &&
                 (F.getName() == "signal" || F.getName() == "bsd_signal" || F.getName() == "sigset")) continue;
        else if (auto *A = dyn_cast<Argument>(V); A && A->getParent() == &F && F.hasLocalLinkage() && !F.hasAddressTaken()) {
          // A file-local forwarder (Qt's change_sigpipe(SIG_IGN)): the
          // handlers are whatever its callers pass.
          for (User *FU : F.users()) {
            auto *FC = dyn_cast<CallBase>(FU);
            if (!FC || FC->getCalledFunction() != &F || A->getArgNo() >= FC->arg_size()) { os << "R\tsignal\t*\n"; continue; }
            Value *X = FC->getArgOperand(A->getArgNo())->stripPointerCasts();
            if (auto *XF = dyn_cast<Function>(X)) os << "R\tsignal\t" << nm(*XF) << "\n";
            else if (!(isa<Constant>(X) && !isa<GlobalValue>(X))) os << "R\tsignal\t*\n";
          }
        }
        else os << "R\tsignal\t*\n";
      } else if (auto *G = dyn_cast<GEPOperator>(U)) {
        APInt O(64, 0);
        if (depth < 4 && G->accumulateConstantOffset(F.getParent()->getDataLayout(), O)) walk(G, off + O.getSExtValue(), depth + 1);
        else os << "R\tsignal\t*\n";
      } else if (auto *CB = dyn_cast<CallBase>(U)) {
        Function *C = directCallee(CB);
        StringRef cn = C ? C->getName() : "";
        // sigaction(act/old), memset, lifetime markers and sigemptyset/sigaddset
        // (which write sa_mask) do not store a handler.
        // `struct sigaction sa = { .sa_handler = handler }` may be a memcpy
        // from a constant initializer (musl's __synccall).
        if (cn.starts_with("llvm.memcpy") && CB->getArgOperand(0)->stripPointerCasts() == P) {
          auto *Src = dyn_cast<GlobalVariable>(CB->getArgOperand(1)->stripPointerCasts());
          Value *H = (off == 0 && Src && Src->isConstant() && Src->hasInitializer()) ? initHandler(Src->getInitializer()) : nullptr;
          if (auto *HF = dyn_cast_or_null<Function>(H)) os << "R\tsignal\t" << nm(*HF) << "\n";
          else if (!(H && isa<Constant>(H) && !isa<GlobalValue>(H))) os << "R\tsignal\t*\n";
          continue;
        }
        if (cn == "sigaction" || cn == "__sigaction" || cn == "__libc_sigaction" || cn == "memset" ||
            cn.starts_with("llvm.lifetime") || cn.starts_with("llvm.memset") || cn == "sigemptyset" ||
            cn == "sigfillset" || cn == "sigaddset" || cn == "sigdelset")
          continue;
        os << "R\tsignal\t*\n";
      } else if (isa<LoadInst>(U) || isa<ICmpInst>(U)) {
        continue;
      } else {
        os << "R\tsignal\t*\n";
      }
    }
  };
  walk(Act, 0, 0);
  (void)any;
}

// Writes the lines that describe a module's code as it is about to be
// generated: at a compile (EmitPass), or at the link (emitLinkFacts).
class FactsWriter {
public:
  FactsWriter(Module &M, raw_ostream &os, TypeIds &typeId, bool Linking)
      : M(M), os(os), typeId(typeId), Linking(Linking), DL(M.getDataLayout()) {}

  void registries() {
    // Registration APIs whose address escapes (called indirectly or stored)
    // make their registry unknown.
    for (const RegistryArg &R : kRegistries) {
      Function *F = M.getFunction(R.callee);
      if (!F) continue;
      for (const Use &U : F->uses()) {
        auto *CB = dyn_cast<CallBase>(U.getUser());
        if (CB && CB->isCallee(&U)) continue;
        // `if (&pthread_create)`-style weak-symbol checks do not escape.
        if (isa<ICmpInst>(U.getUser())) continue;
        // musl's weak_alias(__pthread_once, pthread_once): an alias is the
        // same API under another name, not an escape of its address.
        if (isa<GlobalAlias>(U.getUser())) continue;
        os << "R\t" << R.registry << "\t?\n";
        break;
      }
    }
  }

  void function(Function &F) {
    std::string fn = nm(F);
    os << "F\t" << fn << "\t" << F.arg_size() << "\t" << (F.hasLocalLinkage() ? "I" : "E") << "\t"
       << (F.hasAddressTaken() ? 1 : 0) << "\t" << F.getName() << linkedName(F) << "\n";
    SmallVector<MDNode *, 2> types;
    F.getMetadata(LLVMContext::MD_type, types);
    for (MDNode *T : types) {
      auto *Off = mdconst::dyn_extract<ConstantInt>(T->getOperand(0));
      if (Off && Off->isZero()) os << "T\t" << fn << "\t" << typeId(T->getOperand(1)) << "\n";
    }
    std::vector<std::pair<Instruction *, unsigned>> siteOf;
    unsigned site = 0, nind = 0;
    for (Instruction &I : instructions(F)) {
      if (!isSite(I)) continue;
      auto *CB = cast<CallBase>(&I);
      unsigned s = site++;
      siteOf.push_back({&I, s});
      if (Function *Callee = directCallee(CB)) {
        os << "C\t" << fn << "\t" << s << "\t" << nm(*Callee) << "\n";
        StringRef callee = Callee->getName();
        for (const RegistryArg &R : kRegistries) {
          if (callee != R.callee || R.arg >= CB->arg_size()) continue;
          Value *A = CB->getArgOperand(R.arg)->stripPointerCasts();
          if (isa<ConstantPointerNull>(A)) continue;
          if (auto *Fn = dyn_cast<Function>(A)) os << "R\t" << R.registry << "\t" << nm(*Fn) << linkedName(*Fn) << "\n";
          else if (isa<Constant>(A) && !isa<GlobalValue>(A)) continue; // SIG_IGN, SIG_DFL, ...
          else if (auto *RC = dyn_cast<CallBase>(A); RC && directCallee(RC) && directCallee(RC)->getName() == callee)
            continue; // restoring a value this API returned (already registered)
          else if (auto *PA = dyn_cast<Argument>(A); PA && PA->getParent() == &F)
            // A forwarder registers its own parameter: covered by its
            // callers' records if it is itself a registration API.
            os << "R\t" << R.registry << "\t%" << PA->getArgNo() << "\t" << F.getName() << "\n";
          else os << "R\t" << R.registry << "\t*\n";
        }
        for (const SigactionApi &SA : kSigaction) {
          if (callee != SA.callee || SA.act >= CB->arg_size()) continue;
          sigactionRecords(CB->getArgOperand(SA.act), F, os, [&](const Function &H) { return nm(H) + linkedName(H); });
        }
      } else {
        ++nind;
        std::string sig = wasmSig(CB->getFunctionType(), DL);
        bool any = false;
        if (MDNode *N = CB->getMetadata("kandelo.icall")) {
          for (const MDOperand &O : N->operands()) {
            os << "S\t" << fn << "\t" << s << "\t" << sig << "\ticall\t" << typeId(O.get()) << "\n";
            any = true;
          }
        }
        if (MDNode *N = CB->getMetadata("kandelo.vcall")) {
          for (unsigned i = 0; i + 1 < N->getNumOperands(); i += 2) {
            auto *K = mdconst::dyn_extract<ConstantInt>(N->getOperand(i + 1));
            os << "S\t" << fn << "\t" << s << "\t" << sig << "\tvcall\t"
               << typeId(N->getOperand(i)) << "\t" << (K ? K->getSExtValue() : 0) << "\n";
            any = true;
          }
        }
        if (MDNode *O = CB->getMetadata("kandelo.origin"))
          os << "Y\t" << fn << "\t" << s << "\t" << cast<MDString>(O->getOperand(0))->getString() << "\n";
        else
          os << "Y\t" << fn << "\t" << s << "\tother\tno-origin\n";
        if (!any)
          os << "S\t" << fn << "\t" << s << "\t" << sig << "\tuntyped\t"
             << (F.getMetadata("kandelo.hadtests") ? "" : "fn-without-tests ")
             << describe(CB->getCalledOperand()) << "\n";
      }
      for (unsigned a = 0; a < CB->arg_size(); ++a) {
        Value *A = CB->getArgOperand(a);
        if (auto *K = dyn_cast<ConstantInt>(A); K && K->getBitWidth() <= 64)
          os << "A\t" << fn << "\t" << s << "\t" << a << "\tc\t" << K->getBitWidth() << "\t"
             << K->getZExtValue() << "\n";
        else if (auto *P = dyn_cast<Argument>(A); P && P->getParent() == &F)
          os << "A\t" << fn << "\t" << s << "\t" << a << "\tp\t" << P->getArgNo() << "\n";
      }
    }
    // Conditional reachability of call sites, one integer parameter at a time.
    if (site > 0) {
      for (Argument &P : F.args()) {
        if (!P.getType()->isIntegerTy() || P.getType()->getIntegerBitWidth() > 64) continue;
        std::vector<Use1> uses;
        castUses(&P, true, 0, uses);
        std::set<Value *> injective;
        std::set<uint64_t> cands;
        unsigned w = P.getType()->getIntegerBitWidth();
        auto addCand = [&](const APInt &k, bool) {
          APInt v = k.getBitWidth() >= w ? k.trunc(w) : k.zext(w);
          cands.insert(v.getZExtValue());
        };
        for (Use1 &U : uses) {
          if (U.injective) injective.insert(U.V);
          for (User *Us : U.V->users()) {
            if (auto *IC = dyn_cast<ICmpInst>(Us)) {
              auto *K = dyn_cast<ConstantInt>(IC->getOperand(1));
              if (!K || IC->getOperand(0) != U.V) continue;
              addCand(K->getValue(), U.injective);
              if (!IC->isEquality()) {
                addCand(K->getValue() + 1, U.injective);
                addCand(K->getValue() - 1, U.injective);
              }
            } else if (auto *Sw = dyn_cast<SwitchInst>(Us)) {
              if (Sw->getCondition() != U.V) continue;
              for (auto &Case : Sw->cases()) addCand(Case.getCaseValue()->getValue(), U.injective);
            }
          }
        }
        if (cands.empty() || cands.size() > 64) continue;
        // Record every candidate and `*` when any of them removes a site:
        // the analysis must tell "a candidate with every site reachable"
        // from "not a candidate".
        std::vector<std::pair<std::string, std::string>> rows;
        bool removes = false;
        auto add = [&](const std::set<BasicBlock *> &R, const std::string &val) {
          std::string list;
          unsigned n = 0;
          for (auto &[I, s] : siteOf)
            if (R.count(I->getParent())) { list += (n++ ? "," : "") + std::to_string(s); }
          removes |= n != site;
          rows.push_back({val, list});
        };
        for (uint64_t c : cands) {
          Constant *PV = ConstantInt::get(P.getType(), c);
          add(reachable(F, &P, PV, injective, cands, DL), std::to_string(c));
        }
        add(reachable(F, &P, nullptr, injective, cands, DL), "*");
        if (removes)
          for (auto &[val, list] : rows)
            os << "K\t" << fn << "\t" << P.getArgNo() << "\t" << w << "\t" << val << "\t" << list << "\n";
      }
    }
    os << "D\t" << fn << "\t" << nind << "\t" << site << "\n";
  }

  void vtables() {
    // Vtables: functions at (address point + K) of a class-typed vtable.
    for (GlobalVariable &G : M.globals()) {
      SmallVector<MDNode *, 4> types;
      G.getMetadata(LLVMContext::MD_type, types);
      if (types.empty() || !G.hasInitializer() || G.hasAvailableExternallyLinkage()) continue;
      std::vector<std::pair<uint64_t, Function *>> slots;
      std::function<void(Constant *, uint64_t)> walk = [&](Constant *C, uint64_t base) {
        if (auto *F = dyn_cast<Function>(C->stripPointerCasts())) { slots.push_back({base, F}); return; }
        if (auto *E = dyn_cast<DSOLocalEquivalent>(C)) { slots.push_back({base, E->getGlobalValue() ? dyn_cast<Function>(E->getGlobalValue()) : nullptr}); return; }
        if (auto *NC = dyn_cast<NoCFIValue>(C)) { slots.push_back({base, dyn_cast<Function>(NC->getGlobalValue())}); return; }
        if (isa<ConstantStruct>(C) || isa<ConstantArray>(C)) {
          Type *T = C->getType();
          for (unsigned i = 0; i < C->getNumOperands(); ++i) {
            uint64_t off = isa<StructType>(T)
                ? DL.getStructLayout(cast<StructType>(T))->getElementOffset(i)
                : i * DL.getTypeAllocSize(cast<ArrayType>(T)->getElementType());
            walk(cast<Constant>(C->getOperand(i)), base + off);
          }
        }
      };
      walk(G.getInitializer(), 0);
      for (MDNode *T : types) {
        auto *A = mdconst::dyn_extract<ConstantInt>(T->getOperand(0));
        if (!A) continue;
        uint64_t ap = A->getZExtValue();
        std::string cls = typeId(T->getOperand(1));
        // Member-function-pointer ids (".virtual") never match a virtual
        // call's class id; skip them to keep the section small.
        if (StringRef(cls).ends_with(".virtual")) continue;
        for (auto &[off, F] : slots)
          if (F && off >= ap) os << "V\t" << nm(*F) << "\t" << cls << "\t" << (off - ap) << "\n";
      }
    }
  }

private:
  Module &M;
  raw_ostream &os;
  TypeIds &typeId;
  bool Linking;
  const DataLayout &DL;

  // The name the source facts use for a function. At the link, one from
  // another module may be only a declaration with ThinLTO's name.
  std::string nm(const Function &F) const {
    if (!Linking) return demangle(F.getName().str());
    if (MDNode *Source = F.getMetadata(kSourceName))
      return demangle(cast<MDString>(Source->getOperand(0))->getString().str());
    return demangle(ModuleSummaryIndex::getOriginalNameBeforePromote(F.getName()).str());
  }

  // A field naming the function in the linked module, if it has another name
  // there: `f.llvm.<hash>` for a file-local function ThinLTO made visible to
  // other modules, `f.<n>` where -flto merged two files' functions named f.
  std::string linkedName(const Function &F) const {
    if (!Linking) return "";
    std::string Linked = demangle(F.getName().str());
    return Linked == nm(F) ? "" : "\t" + Linked;
  }
};

const char kHeader[] = "#kandelo-calltypes\t5\n";

// A facts chunk as the length-framed zlib form the instrumenter also reads.
std::string framed(StringRef Text) {
  if (!compression::zlib::isAvailable())
    report_fatal_error("kandelo-calltypes: LLVM requires zlib support for large compiler-facts chunks");
  SmallVector<uint8_t, 0> compressed;
  compression::zlib::compress(arrayRefFromStringRef(Text), compressed);
  std::string stored("KCTZ\0\0\0\1", 8);
  stored.resize(24);
  support::endian::write64le(stored.data() + 8, Text.size());
  support::endian::write64le(stored.data() + 16, compressed.size());
  stored.append(reinterpret_cast<const char *>(compressed.data()), compressed.size());
  return stored;
}

// Add one chunk to the object's `kandelo.calltypes` custom section (see the
// header).
void addChunk(Module &M, StringRef Chunk) {
  LLVMContext &Ctx = M.getContext();
  M.getOrInsertNamedMetadata("wasm.custom_sections")
      ->addOperand(MDNode::get(Ctx, {MDString::get(Ctx, kSectionName), MDString::get(Ctx, Chunk)}));
}

void addCodeChunk(Module &M, StringRef Text) {
  // LLVM-sized programs can accumulate more than wasm-ld's 32-bit section
  // limit in these repetitive names/flow records. Preserve every fact in
  // a length-framed zlib chunk; the instrumenter decodes each chunk before
  // parsing the unchanged format-5 text. Small chunks retain their format.
  if (Text.size() >= 1024 * 1024) addChunk(M, framed(Text));
  else addChunk(M, Text);
}

// Facts about the source that do not depend on the generated code.
void sourceLines(Module &M, raw_ostream &os) {
  // Flow facts collected before optimization (TagPass).
  os << flowFacts()[&M];
  flowFacts().erase(&M);
  // Globals that only ever hold already-installed signal handlers.
  for (GlobalVariable &G : M.globals())
    if (oldactOnly(&G)) os << "O\t" << G.getName() << "\n";
  // Function-pointer conversions seen in the AST (KandeloFnCasts.cpp).
  os << kandeloAstFacts();
}

// Give a module that will be optimized at the link what emitLinkFacts needs.
void prepareForLink(Module &M) {
  LLVMContext &Ctx = M.getContext();
  std::string Unit = moduleId(M);
  TypeIds typeId(Unit);
  auto text = [&](Metadata *MD) { return MDString::get(Ctx, typeId(MD)); };
  auto global = [&](GlobalObject &G) {
    SmallVector<MDNode *, 4> types;
    G.getMetadata(LLVMContext::MD_type, types);
    if (llvm::all_of(types, [](MDNode *T) { return isa<MDString>(T->getOperand(1)); })) return;
    G.eraseMetadata(LLVMContext::MD_type);
    for (MDNode *T : types)
      G.addMetadata(LLVMContext::MD_type, *MDNode::get(Ctx, {T->getOperand(0), text(T->getOperand(1))}));
  };
  MDString *UnitName = MDString::get(Ctx, Unit);
  for (Function &F : M) {
    if (F.isDeclaration()) continue;
    F.setMetadata(kSourceName, MDNode::get(Ctx, {MDString::get(Ctx, F.getName()), UnitName}));
    global(F);
    for (Instruction &I : instructions(F))
      // Each type id is a node or a string; a virtual call's offset is a
      // constant.
      for (const char *Kind : {"kandelo.icall", "kandelo.vcall"})
        if (MDNode *N = I.getMetadata(Kind)) {
          SmallVector<Metadata *, 4> ops;
          for (const MDOperand &O : N->operands()) ops.push_back(isa<MDNode>(O.get()) ? text(O.get()) : O.get());
          I.setMetadata(Kind, MDNode::get(Ctx, ops));
        }
  }
  for (GlobalVariable &G : M.globals()) global(G);
  std::string Lines;
  raw_string_ostream os(Lines);
  os << kHeader << "M\t" << Unit << "\n";
  sourceLines(M, os);
  M.getOrInsertNamedMetadata(kUnitName)
      ->addOperand(MDNode::get(Ctx, {MDString::get(Ctx, M.getSourceFileName()), MDString::get(Ctx, framed(os.str()))}));
}

// Write the facts of a module made from units that prepareForLink prepared,
// once link-time optimization has finished with it. A ThinLTO module is one
// unit, plus a copy of the kandelo.unit node of each module it imports from
// (IRLinker::linkNamedMDNodes); those modules write their own.
void emitLinkFacts(Module &M, bool ThinLTO) {
  std::string Lines;
  raw_string_ostream os(Lines);
  os << kHeader;
  TypeIds typeId(M.getModuleIdentifier());
  FactsWriter Facts(M, os, typeId, true);
  Facts.registries();
  Metadata *Unit = nullptr;
  for (Function &F : M) {
    // An available_externally function is another module's, copied here to be
    // inlined. One without a source was compiled without the plugin, or made
    // by a link-time pass: the instrumenter must not take it as described.
    if (F.isDeclarationForLinker()) continue;
    MDNode *Source = F.getMetadata(kSourceName);
    if (!Source) continue;
    if (Source->getOperand(1) != Unit) {
      Unit = Source->getOperand(1);
      os << "M\t" << cast<MDString>(Unit)->getString() << "\n";
    }
    Facts.function(F);
  }
  Facts.vtables();
  if (os.str() != kHeader) addCodeChunk(M, os.str());
  NamedMDNode *Units = M.getNamedMetadata(kUnitName);
  if (!Units) return;
  for (MDNode *N : Units->operands()) {
    // The module's own node comes before those it imported.
    if (ThinLTO && cast<MDString>(N->getOperand(0))->getString() != M.getSourceFileName()) break;
    addChunk(M, cast<MDString>(N->getOperand(1))->getString());
    if (ThinLTO) break;
  }
  Units->eraseFromParent();
}

struct EmitPass : PassInfoMixin<EmitPass> {
  ThinOrFullLTOPhase Phase;
  explicit EmitPass(ThinOrFullLTOPhase Phase) : Phase(Phase) {}

  PreservedAnalyses run(Module &M, ModuleAnalysisManager &) {
    std::string text;
    raw_string_ostream os(text);
    if (Phase == ThinOrFullLTOPhase::ThinLTOPreLink || Phase == ThinOrFullLTOPhase::FullLTOPreLink) {
      prepareForLink(M);
    } else if (M.getNamedMetadata(kUnitName)) {
      // Clang is compiling bitcode that a -flto compile wrote.
      emitLinkFacts(M, Phase == ThinOrFullLTOPhase::ThinLTOPostLink);
    } else {
      os << kHeader;
      os << "M\t" << moduleId(M) << "\n";
      TypeIds typeId(moduleId(M));
      FactsWriter Facts(M, os, typeId, false);
      Facts.registries();
      for (Function &F : M)
        if (!F.isDeclaration()) Facts.function(F);
      sourceLines(M, os);
      Facts.vtables();
      os.flush();
      addCodeChunk(M, text);
    }
    flowFacts().erase(&M);
    kandeloAstFacts().clear();
    kandeloModuleId().clear();
    kandeloPathRemapper() = nullptr;
    kandeloOtherSanitizers() = true;
    kandeloUnprototypedCalls().clear();
    if (!OutPath.empty()) {
      std::error_code EC;
      raw_fd_ostream file(OutPath, EC, sys::fs::OF_Text);
      if (EC) report_fatal_error(Twine("kandelo-calltypes: cannot write ") + OutPath + ": " + EC.message());
      file << text;
    }
    // Only metadata was added; no analysis is invalidated.
    return PreservedAnalyses::all();
  }
};

struct LinkFactsPass : ModulePass {
  static char ID;
  LinkFactsPass() : ModulePass(ID) {}
  StringRef getPassName() const override { return "Kandelo link-time compiler facts"; }
  void getAnalysisUsage(AnalysisUsage &AU) const override { AU.setPreservesAll(); }
  bool runOnModule(Module &M) override {
    // -flto merges every unit into one module, which llvm/lib/LTO names so.
    emitLinkFacts(M, M.getModuleIdentifier() != "ld-temp.o");
    return true;
  }
};
char LinkFactsPass::ID = 0;

} // namespace

// Called by wasm-ld (sdk/lld's patch to lld/wasm/LTO.cpp) with the passes that
// generate code for one module at the link.
extern "C" void kandeloAddLinkFactsPass(legacy::PassManager &PM) { PM.add(new LinkFactsPass()); }

// Schedule the two passes. The plugin library registers them for
// -fpass-plugin; compiled into clang (KANDELO_CALLTYPES_STATIC), the Clang
// half registers them when `-add-plugin kandelo-fncasts` activates it.
void kandeloRegisterCallTypesPasses(PassBuilder &PB) {
  PB.registerPipelineStartEPCallback(
      [](ModulePassManager &MPM, OptimizationLevel) {
        MPM.addPass(MainEnvpPass());
        MPM.addPass(TagPass());
        MPM.addPass(UnprototypedCallPass()); // reads TagPass's type ids
      });
  PB.registerOptimizerLastEPCallback(
      [](ModulePassManager &MPM, OptimizationLevel, ThinOrFullLTOPhase Phase) { MPM.addPass(EmitPass(Phase)); });
}

#ifndef KANDELO_CALLTYPES_STATIC
extern "C" LLVM_ATTRIBUTE_WEAK PassPluginLibraryInfo llvmGetPassPluginInfo() {
  return {LLVM_PLUGIN_API_VERSION, "KandeloCallTypes", "0.4", kandeloRegisterCallTypesPasses};
}
#endif
