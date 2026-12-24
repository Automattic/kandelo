// KandeloFnCasts: the Clang (AST) half of the KandeloCallTypes plugin,
// loaded by the Kandelo SDK as `-add-plugin kandelo-fncasts` (see
// KandeloCallTypes.cpp for how the facts reach the object file).
//
// Fork sinks (docs/plans/2026-10-02-fork-sinks.md,
// "Type-unsafe function pointers"). The fork-path analysis matches an
// indirect call to a target by exact C/C++ function type (CFI type ids).
// That is only safe for functions whose address never reaches a call
// through a different function type. Such a type change is visible in the
// source before LLVM's opaque pointers erase it, so this pass records every
// place it can happen. The analysis matches the functions involved by Wasm
// signature (today's rule) and every other function exactly.
//
// Lines, appended to the `kandelo.calltypes` section text by the LLVM pass
// (same dylib, same process; this consumer runs before code generation):
//   Q	fn	type        fn's address is taken here; type = its function type
//   W	fn	to          fn's address is converted to function type `to`, or to
//                      a non-function type (`*`: void *, an integer, ...)
//   Z	from	to      a function-pointer value of type `from` (not a direct
//                      reference) is converted to `to`; `*` = not a function
//                      type (e.g. void * converted back to a function pointer)
//   G	fn	record      fn's address is stored in a field of `record`
//                      (initializer or member assignment)
//   H	record	to      a pointer to `record`, which holds function pointers,
//                      is converted to a pointer to a different non-void type
//                      (struct punning): its functions may be called as `to`.
//                      `to` is the function type the destination designates
//                      (`void (**)(void)` -> void(void)), each function-pointer
//                      field type of a destination record, or `*`.
// The opaque pool. Memory that passes through `void *`, `char *` or an
// integer loses its type, so the pass models it as one pool:
//   - a record holding function pointers whose pointer is converted to or
//     from such a type enters the pool: `J record` (its functions may be
//     read back as anything in the pool) and `U t` for each of its
//     function-pointer field types t (anything in the pool may be read back
//     as t);
//   - a union holding function pointers is always in the pool (its members
//     alias by definition);
//   - a non-matching pointer converted to `t **` reads the pool as t
//     (`U t`).
// `J`/`U` are separate from `H`/`Z` so the analysis can measure the pool's
// cost on its own (fpa `--rule pool`).
// Fresh allocations (malloc, operator new, ...) hold no functions, and
// `memset`/`free`-style calls or a `memcpy` between two pointers to the same
// type do not move functions between types; they do not enter the pool.
// Types are clang's canonical type mangling (the CFI type id string, e.g.
// _ZTSFvPvE); names are demangled like the LLVM pass's names.
#include "clang/AST/ASTConsumer.h"
#include "clang/AST/ASTContext.h"
#include "clang/AST/Expr.h"
#include "clang/AST/Mangle.h"
#include "clang/AST/RecursiveASTVisitor.h"
#include "clang/Basic/DiagnosticCategories.h"
#include "clang/Basic/DiagnosticDriver.h"
#include "clang/CodeGen/CGFunctionInfo.h"
#include "clang/CodeGen/CodeGenABITypes.h"
#include "clang/CodeGen/ModuleBuilder.h"
#include "clang/Frontend/CompilerInstance.h"
#include "clang/Frontend/FrontendPluginRegistry.h"
#ifdef KANDELO_CALLTYPES_STATIC
#include "llvm/Passes/PassBuilder.h"
#endif
#include "llvm/ADT/STLExtras.h"
#include "llvm/ADT/SmallString.h"
#include "llvm/ADT/StringExtras.h"
#include "llvm/Demangle/Demangle.h"
#include "llvm/IR/DataLayout.h"
#include "llvm/IR/DerivedTypes.h"
#include "llvm/IR/LLVMContext.h"
#include "llvm/IR/Module.h"
#include "llvm/Support/raw_ostream.h"
#include <map>
#include <memory>
#include <optional>
#include <set>
#include <string>

using namespace clang;

#ifdef KANDELO_CALLTYPES_STATIC
void kandeloRegisterCallTypesPasses(llvm::PassBuilder &PB); // KandeloCallTypes.cpp
#endif

std::string &kandeloAstFacts() {
  static std::string s;
  return s;
}

std::string &kandeloModuleId() {
  static std::string s;
  return s;
}

// True until a translation unit proves otherwise: the LLVM half removes
// cfi-icall's unused check data only when no other sanitizer could own it.
bool &kandeloOtherSanitizers() {
  static bool b = true;
  return b;
}

// Type ids of the function types whose calls through a pointer may pass more
// than the function takes: the unprototyped ones, and with the
// `callback-casts` plugin argument the prototyped ones too. C mangles
// `int ()` differently from `int (void)`, so clang's CFI type id on a call
// says which it is (ExtraArgumentsPass).
std::set<std::string> &kandeloExtraArgumentCalls() {
  static std::set<std::string> s;
  return s;
}

// [SDK-WORKAROUND: callback-casts] (docs/sdk-workarounds.md)
// Set by --kandelo-callback-casts. WHY opt-in: every indirect call gains a
// type test, and most programs never cast a function to a longer type.
static bool &callbackCasts() {
  static bool b = false;
  return b;
}

// Shared with the LLVM pass, which receives Clang's printed IR names after
// their source locations have been rendered. Keep only the active unit's maps.
LangOptions &kandeloRecordPathOptions() {
  static LangOptions Options;
  return Options;
}

void kandeloClearRecordPathOptions() {
  kandeloRecordPathOptions().MacroPrefixMap.clear();
}

std::string kandeloRemapIRRecordName(llvm::StringRef Name) {
  const LangOptions &Options = kandeloRecordPathOptions();
  if (Options.MacroPrefixMap.empty()) return Name.str();

  // A template specialization containing a lambda can print "(lambda at
  // file:line:column)" inside the IR struct name. Remap the filename without
  // merging lambdas from different locations.
  constexpr llvm::StringLiteral Marker = "(lambda at ";
  std::string Result;
  llvm::raw_string_ostream Out(Result);
  for (size_t MarkerPos = Name.find(Marker); MarkerPos != llvm::StringRef::npos;
       MarkerPos = Name.find(Marker)) {
    size_t FileStart = MarkerPos + Marker.size();
    Out << Name.take_front(FileStart);
    Name = Name.drop_front(FileStart);
    size_t Close = Name.find(')');
    for (; Close != llvm::StringRef::npos; Close = Name.find(')', Close + 1)) {
      llvm::StringRef Location = Name.take_front(Close);
      auto [FileAndLine, Column] = Location.rsplit(':');
      auto [File, Line] = FileAndLine.rsplit(':');
      unsigned Number;
      if (File.empty() || Line.getAsInteger(10, Number) || Column.getAsInteger(10, Number))
        continue;
      llvm::SmallString<256> Path(File);
      Options.remapPathPrefix(Path);
      Out << Path << Location.drop_front(File.size()) << ')';
      Name = Name.drop_front(Close + 1);
      break;
    }
    if (Close == llvm::StringRef::npos) break;
  }
  Out << Name;
  return Result;
}

namespace {

// Applies -ffile-prefix-map / -fmacro-prefix-map to the file names clang
// prints for anonymous records ("union (unnamed at <file>:415:5)"). WHY:
// those names are written into the object as record and slot names, and
// clang does not remap them by itself, so without this every object holding
// an anonymous record carries its build directory and stops being
// reproducible. Clang's debug info uses the same hook for the same reason.
class PathRemapper : public PrintingCallbacks {
public:
  explicit PathRemapper(const LangOptions &LO) : LO(LO) {}
  std::string remapPath(StringRef Path) const override {
    llvm::SmallString<256> P(Path);
    LO.remapPathPrefix(P);
    return std::string(P);
  }

private:
  const LangOptions &LO;
};

// D's qualified name, with anonymous-record locations remapped.
std::string qualifiedName(const NamedDecl *D) {
  const ASTContext &C = D->getASTContext();
  PathRemapper Remap(C.getLangOpts());
  PrintingPolicy Policy = C.getPrintingPolicy();
  Policy.Callbacks = &Remap;
  std::string s;
  llvm::raw_string_ostream os(s);
  D->printQualifiedName(os, Policy);
  return s;
}

// The record a declarator of type T declares, looking through pointers and
// arrays: the R in `struct { ... } x[4]` or `union { ... } *p`.
const RecordDecl *declaredRecord(QualType T) {
  for (;;) {
    T = T.getCanonicalType();
    if (const auto *A = dyn_cast<ArrayType>(T.getTypePtr())) T = A->getElementType();
    else if (const auto *P = T->getAs<PointerType>()) T = P->getPointeeType();
    else break;
  }
  const auto *RT = T->getAs<RecordType>();
  return RT ? RT->getDecl() : nullptr;
}

// A record's name as a fact: the join key that matches its fields, stores
// and read-backs across every unit of the program. A tagged or typedef'd
// record is its qualified name. An anonymous record is named by where it
// sits, never by its source location: its scope's record name plus the
// declarator that uses it (`src::<union u>`, `<struct options>`), or the
// field index for an unnamed member. WHY: clang spells anonymous records as
// "union (unnamed at <file>:<line>:<col>)", and one header reaches
// different units through different paths (a library's source tree, its
// installed include directory). Those spellings would split one record into
// several, and the effective-type rule would then cut real flows between
// them as "unrelated types". Records that cannot be told apart this way
// share one name, which merges their facts: conservative, never unsound.
std::string recordName(const RecordDecl *R) {
  if (R->getIdentifier() || R->getTypedefNameForAnonDecl()) {
    std::string n = qualifiedName(R);
    return n.empty() ? "<anon>" : n;
  }
  const Decl *Scope = Decl::castFromDeclContext(R->getDeclContext());
  std::string prefix;
  if (const auto *P = dyn_cast<RecordDecl>(Scope)) prefix = recordName(P) + "::";
  else if (const auto *N = dyn_cast<NamedDecl>(Scope)) prefix = qualifiedName(N) + "::";
  std::string kind = R->getKindName().str();
  for (const Decl *D = R->getNextDeclInContext(); D; D = D->getNextDeclInContext()) {
    const auto *DD = dyn_cast<DeclaratorDecl>(D);
    if (!DD || declaredRecord(DD->getType()) != R) break;
    if (!DD->getName().empty()) return prefix + "<" + kind + " " + DD->getName().str() + ">";
    if (const auto *F = dyn_cast<FieldDecl>(DD))
      return prefix + "<" + kind + " #" + std::to_string(F->getFieldIndex()) + ">";
    break;
  }
  return prefix + "<" + kind + ">";
}

// The function type a value of type T designates or points to, if any.
const FunctionType *fnType(QualType T) {
  T = T.getCanonicalType();
  if (const auto *R = T->getAs<ReferenceType>()) T = R->getPointeeType().getCanonicalType();
  if (const auto *P = T->getAs<PointerType>()) T = P->getPointeeType().getCanonicalType();
  else if (const auto *M = T->getAs<MemberPointerType>()) T = M->getPointeeType().getCanonicalType();
  return T->getAs<FunctionType>();
}

// Does record R hold a function pointer (directly, in an array, or in a
// nested record)?
bool holdsFnPointers(const RecordDecl *R, int depth = 0) {
  if (!R || depth > 4) return false;
  R = R->getDefinition();
  if (!R) return false;
  for (const FieldDecl *F : R->fields()) {
    QualType T = F->getType().getCanonicalType();
    while (const auto *A = dyn_cast<ArrayType>(T.getTypePtr())) T = A->getElementType().getCanonicalType();
    if (fnType(T) && !T->isFunctionType()) return true;
    if (const auto *RT = T->getAs<RecordType>())
      if (holdsFnPointers(RT->getDecl(), depth + 1)) return true;
  }
  return false;
}

const RecordDecl *pointeeRecord(QualType T) {
  T = T.getCanonicalType();
  if (const auto *P = T->getAs<PointerType>())
    if (const auto *RT = P->getPointeeType()->getAs<RecordType>()) return RT->getDecl();
  return nullptr;
}

class Visitor : public RecursiveASTVisitor<Visitor> {
public:
  Visitor(ASTContext &C) : Ctx(C), MC(C.createMangleContext()) {}

  bool VisitCastExpr(CastExpr *E) {
    QualType From = E->getSubExpr()->getType(), To = E->getType();
    const FunctionType *FF = fnType(From), *FT = fnType(To);
    if (FF || FT) {
      if (FF && FT && Ctx.hasSameType(QualType(FF, 0), QualType(FT, 0))) return true;
      std::string to = FT ? mangleType(QualType(FT, 0)) : "*";
      if (const FunctionDecl *FD = referencedFn(E->getSubExpr())) {
        add("W\t" + name(FD) + "\t" + to);
      } else {
        add("Z\t" + (FF ? mangleType(QualType(FF, 0)) : std::string("*")) + "\t" + to);
      }
      return true;
    }
    // `(t **) p` from a pointer to anything else reads the pool as t.
    if (To->isPointerType()) {
      QualType PT = To->getPointeeType().getCanonicalType();
      const FunctionType *FE = fnType(PT);
      if (FE && !PT->isFunctionType() && !SafeArg.count(E) && !isNull(E->getSubExpr()) &&
          !(From->isPointerType() && Ctx.hasSameType(From->getPointeeType().getCanonicalType(), PT)))
        add("U\t" + mangleType(QualType(FE, 0)));
    }
    // The opaque pool: a record holding function pointers converted to or
    // from void *, char * or an integer.
    if (!SafeArg.count(E)) {
      const RecordDecl *RIn = pointeeRecord(From), *ROut = pointeeRecord(To);
      if (RIn && holdsFnPointers(RIn) && isOpaque(To)) pool(RIn);
      if (ROut && holdsFnPointers(ROut) && isOpaque(From) && !isFresh(E->getSubExpr()) && !isNull(E->getSubExpr()))
        pool(ROut);
    }
    // Struct punning: a pointer to a record that holds function pointers
    // converted to a pointer to some other non-void, non-char type.
    const RecordDecl *RF = pointeeRecord(From);
    if (RF && holdsFnPointers(RF) && To->isPointerType()) {
      QualType PT = To->getPointeeType().getCanonicalType();
      const RecordDecl *RT = pointeeRecord(To);
      bool same = RT && RT->getCanonicalDecl() == RF->getCanonicalDecl();
      bool opaque = PT->isVoidType() || PT->isCharType();
      // A derived-to-base C++ conversion is not punning.
      bool base = E->getCastKind() == CK_DerivedToBase || E->getCastKind() == CK_UncheckedDerivedToBase ||
                  E->getCastKind() == CK_BaseToDerived;
      if (!same && !opaque && !base) {
        std::set<std::string> tos;
        QualType E2 = PT;
        while (const auto *A = dyn_cast<ArrayType>(E2.getTypePtr())) E2 = A->getElementType().getCanonicalType();
        if (const FunctionType *FE = fnType(E2); FE && !E2->isFunctionType())
          tos.insert(mangleType(QualType(FE, 0)));
        else if (RT)
          fieldFnTypes(RT, tos);
        if (tos.empty()) tos.insert("*");
        for (const std::string &t : tos) add("H\t" + recordName(RF) + "\t" + t);
      }
    }
    return true;
  }

  bool VisitDeclRefExpr(DeclRefExpr *E) {
    // Q: every address-taken function and its type. Direct callees are
    // filtered by the parent check in TraverseCallExpr below.
    if (const auto *FD = dyn_cast<FunctionDecl>(E->getDecl()))
      if (!InCallee.count(E)) add("Q\t" + name(FD) + "\t" + mangleType(FD->getType()));
    return true;
  }

  bool VisitCallExpr(CallExpr *E) {
    if (const Expr *C = E->getCallee())
      if (const auto *D = dyn_cast<DeclRefExpr>(C->IgnoreParenImpCasts())) InCallee.insert(D);
    // Arguments of calls that never move a function between types.
    const FunctionDecl *FD = E->getDirectCallee();
    if (!FD)
      if (const FunctionType *T = fnType(E->getCallee()->getType());
          T && (isa<FunctionNoProtoType>(T) ||
                (callbackCasts() && !cast<FunctionProtoType>(T)->isVariadic() && !T->isDependentType())))
        kandeloExtraArgumentCalls().insert(mangleType(QualType(T, 0)));
    if (!FD || !FD->getIdentifier()) return true;
    llvm::StringRef n = FD->getName();
    static const std::set<std::string> kNoMove = {
        "free", "memset", "bzero", "explicit_bzero", "memcmp", "munmap", "g_free", "cfree", "__builtin_memset"};
    auto markArgs = [&] {
      for (Expr *A : E->arguments())
        if (auto *IC = dyn_cast<ImplicitCastExpr>(A)) SafeArg.insert(IC);
    };
    if (kNoMove.count(n.str())) markArgs();
    if ((n == "memcpy" || n == "memmove" || n == "__builtin_memcpy" || n == "__builtin_memmove") && E->getNumArgs() >= 2) {
      QualType D = E->getArg(0)->IgnoreParenImpCasts()->getType(), S2 = E->getArg(1)->IgnoreParenImpCasts()->getType();
      if (D->isPointerType() && S2->isPointerType() &&
          Ctx.hasSameUnqualifiedType(D->getPointeeType(), S2->getPointeeType()))
        markArgs();
    }
    return true;
  }

  bool VisitRecordDecl(RecordDecl *R) {
    // Union members alias: whatever is stored through one may be read
    // through another.
    if (R->isUnion() && R->isCompleteDefinition() && holdsFnPointers(R)) pool(R);
    return true;
  }

  bool VisitInitListExpr(InitListExpr *E) {
    // The traversal visits the syntactic form (designators intact); the
    // semantic form lists each field's initializer in field order.
    if (!E->isSemanticForm() && E->getSemanticForm()) E = E->getSemanticForm();
    const RecordType *RT = E->getType()->getAs<RecordType>();
    if (!RT) return true;
    for (unsigned i = 0; i < E->getNumInits(); ++i)
      if (const FunctionDecl *FD = referencedFn(E->getInit(i)))
        add("G\t" + name(FD) + "\t" + recordName(RT->getDecl()));
    return true;
  }

  bool VisitBinaryOperator(BinaryOperator *E) {
    if (!E->isAssignmentOp()) return true;
    const auto *M = dyn_cast<MemberExpr>(E->getLHS()->IgnoreParenImpCasts());
    if (!M) return true;
    const FunctionDecl *FD = referencedFn(E->getRHS());
    if (!FD) return true;
    QualType B = M->getBase()->getType();
    if (M->isArrow() && B->isPointerType()) B = B->getPointeeType();
    if (const auto *RT = B->getAs<RecordType>()) add("G\t" + name(FD) + "\t" + recordName(RT->getDecl()));
    return true;
  }

  // Visit callees before the DeclRefExprs inside them.
  bool TraverseCallExpr(CallExpr *E) {
    VisitCallExpr(E);
    return RecursiveASTVisitor::TraverseCallExpr(E);
  }

private:
  ASTContext &Ctx;
  std::unique_ptr<MangleContext> MC;
  std::set<const DeclRefExpr *> InCallee;
  std::set<std::string> Seen;
  std::set<const Expr *> SafeArg;

  // Enter the opaque pool (see the header).
  void pool(const RecordDecl *R) {
    std::set<std::string> ts;
    fieldFnTypes(R, ts);
    add("J\t" + recordName(R));
    for (const std::string &t : ts) add("U\t" + t);
    // Nested records' functions are R's functions too.
    if ((R = R->getDefinition()))
      for (const FieldDecl *F : R->fields()) {
        QualType T = F->getType().getCanonicalType();
        while (const auto *A = dyn_cast<ArrayType>(T.getTypePtr())) T = A->getElementType().getCanonicalType();
        if (const auto *RT = T->getAs<RecordType>(); RT && holdsFnPointers(RT->getDecl()))
          add("J\t" + recordName(RT->getDecl()));
      }
  }

  static bool isOpaque(QualType T) {
    T = T.getCanonicalType();
    if (T->isIntegerType()) return true;
    if (!T->isPointerType()) return false;
    QualType P = T->getPointeeType().getCanonicalType();
    return P->isVoidType() || P->isCharType();
  }

  static bool isNull(const Expr *E) {
    E = E->IgnoreParenCasts();
    return isa<CXXNullPtrLiteralExpr>(E) || isa<GNUNullExpr>(E) ||
           (isa<IntegerLiteral>(E) && cast<IntegerLiteral>(E)->getValue() == 0);
  }

  // Fresh memory holds no functions.
  static bool isFresh(const Expr *E) {
    E = E->IgnoreParenCasts();
    if (isa<CXXNewExpr>(E)) return true;
    const auto *C = dyn_cast<CallExpr>(E);
    const FunctionDecl *FD = C ? C->getDirectCallee() : nullptr;
    if (!FD) return false;
    if (FD->getOverloadedOperator() == OO_New || FD->getOverloadedOperator() == OO_Array_New) return true;
    if (!FD->getIdentifier()) return false;
    static const std::set<std::string> kAlloc = {
        "malloc", "calloc", "realloc", "aligned_alloc", "memalign", "valloc", "alloca", "__builtin_alloca",
        "g_malloc", "g_malloc0", "g_realloc", "g_try_malloc", "g_try_malloc0", "g_slice_alloc", "g_slice_alloc0",
        "mmap", "operator new"};
    return kAlloc.count(FD->getName().str());
  }

  // Function types of R's function-pointer fields (arrays, nested records).
  void fieldFnTypes(const RecordDecl *R, std::set<std::string> &out, int depth = 0) {
    if (!R || depth > 4 || !(R = R->getDefinition())) return;
    for (const FieldDecl *F : R->fields()) {
      QualType T = F->getType().getCanonicalType();
      while (const auto *A = dyn_cast<ArrayType>(T.getTypePtr())) T = A->getElementType().getCanonicalType();
      if (const FunctionType *FT = fnType(T); FT && !T->isFunctionType()) out.insert(mangleType(QualType(FT, 0)));
      else if (const auto *RT = T->getAs<RecordType>()) fieldFnTypes(RT->getDecl(), out, depth + 1);
    }
  }

  void add(const std::string &line) {
    if (Seen.insert(line).second) kandeloAstFacts() += line + "\n";
  }

  static const FunctionDecl *referencedFn(const Expr *E) {
    E = E->IgnoreParenCasts();
    if (const auto *U = dyn_cast<UnaryOperator>(E); U && U->getOpcode() == UO_AddrOf)
      E = U->getSubExpr()->IgnoreParenCasts();
    if (const auto *D = dyn_cast<DeclRefExpr>(E)) return dyn_cast<FunctionDecl>(D->getDecl());
    if (const auto *M = dyn_cast<MemberExpr>(E)) return dyn_cast<FunctionDecl>(M->getMemberDecl());
    return nullptr;
  }

  std::string mangleType(QualType T) {
    std::string s;
    llvm::raw_string_ostream os(s);
    MC->mangleCanonicalTypeName(T.getCanonicalType(), os);
    return s;
  }

  std::string name(const FunctionDecl *FD) {
    if (isa<CXXConstructorDecl>(FD) || isa<CXXDestructorDecl>(FD)) return qualifiedName(FD);
    std::string s;
    if (MC->shouldMangleDeclName(FD)) {
      llvm::raw_string_ostream os(s);
      MC->mangleName(GlobalDecl(FD), os);
      return llvm::demangle(s);
    }
    return FD->getName().str();
  }

};


// ---------------------------------------------------------------- slots
//
// Per-slot tracking of untyped pointers (the precise form of the opaque
// pool). A slot is a place an untyped value (void *, char *, a pointer-
// sized integer) can live:
//   l:<fn>:<var>  local      p:<fn>:<k>  parameter     r:<fn>  return value
//   g:<var>       global     f:<rec>.<field>  field (unions: f:<union>.*)
//   pt:<type>:<k> parameter of any function of type   rt:<type>  its return
//   v:<fn>        the variadic arguments of fn         *  unknown
// Origins are what an untyped value can carry:
//   @rec:<R>  a pointer to record R (holding function pointers)
//   @fn:<f>   function f's address   @ty:<T>  some function of type T
// Lines:
//   SE  from to        a value flows from slot/origin `from` into slot `to`
//   SO  slot record    the slot's value is read back as a pointer to record
//   SF  slot type      the slot's value is read back as a function of type
//   SD  slot type      memory the slot points to is read as a function of type
//   SL  type k fn      function fn has type `type`; its parameter k (or `ret`)
//                      is the slot pt:type:k (rt:type) for indirect calls
//   FT  record type    record has a function-pointer field of this type
//   NR  record inner   record embeds record `inner`
//   SC  site callee caller   call site `rc:<site>` calls callee from caller
//   SA  site k source  argument k of that call carries `source`
//   JS  fn buffer      fn calls setjmp/sigsetjmp on `buffer` (a slot name,
//                      or `*` when the buffer cannot be named)
//   JL  fn buffer      fn calls longjmp/siglongjmp on `buffer`
// A direct call's result is its own slot rc:<site>. The analysis computes
// which parameters each function returns and feeds rc:<site> from those
// arguments at this call, so pass-through helpers (realloc wrappers,
// container_of, memset) do not merge their callers.
// The analysis propagates origins along SE edges; an origin read back as a
// different record or function type is a call through another type.
class SlotVisitor : public RecursiveASTVisitor<SlotVisitor> {
public:
  SlotVisitor(ASTContext &C) : Ctx(C), MC(C.createMangleContext()) {}

  bool TraverseFunctionDecl(FunctionDecl *F) {
    const FunctionDecl *Saved = Cur;
    Cur = F;
    if (F->doesThisDeclarationHaveABody()) declareFunction(F);
    bool r = RecursiveASTVisitor::TraverseFunctionDecl(F);
    Cur = Saved;
    return r;
  }
  bool TraverseCXXMethodDecl(CXXMethodDecl *F) {
    const FunctionDecl *Saved = Cur;
    Cur = F;
    if (F->doesThisDeclarationHaveABody()) declareFunction(F);
    bool r = RecursiveASTVisitor::TraverseCXXMethodDecl(F);
    Cur = Saved;
    return r;
  }

  bool VisitVarDecl(VarDecl *V) {
    if (isa<ParmVarDecl>(V) || !V->hasInit()) return true;
    if (isTracked(V->getType())) flow(V->getInit(), varSlot(V));
    return true;
  }

  bool VisitBinaryOperator(BinaryOperator *E) {
    if (E->getOpcode() != BO_Assign) return true;
    const Expr *L = E->getLHS()->IgnoreParenImpCasts();
    std::string t = targetSlot(L);
    if (t.empty()) return true;
    if (isTracked(L->getType())) flow(E->getRHS(), t);
    else if (fnPtr(L->getType()) && isUnionField(L)) {
      // A function stored through a union member: any member may read it.
      for (const std::string &o : fnOrigins(E->getRHS())) edge(o, t);
    }
    return true;
  }

  bool VisitInitListExpr(InitListExpr *E) {
    if (!E->isSemanticForm() && E->getSemanticForm()) E = E->getSemanticForm();
    const RecordType *RT = E->getType()->getAs<RecordType>();
    if (!RT) return true;
    const RecordDecl *R = RT->getDecl();
    unsigned i = 0;
    for (const FieldDecl *F : R->fields()) {
      if (i >= E->getNumInits()) break;
      const Expr *I = E->getInit(i++);
      std::string t = fieldSlot(R, F);
      if (isTracked(F->getType())) flow(I, t);
      else if (R->isUnion() && fnPtr(F->getType()))
        for (const std::string &o : fnOrigins(I)) edge(o, t);
      if (R->isUnion()) break; // a union initializes one member
    }
    return true;
  }

  bool VisitCallExpr(CallExpr *E) {
    const FunctionDecl *FD = E->getDirectCallee();
    // setjmp/longjmp buffer identity: wasm's setjmp lowering lands a
    // longjmp only in a frame that called setjmp on the same buffer.
    if (FD && FD->getIdentifier() && E->getNumArgs() >= 1 && Cur) {
      llvm::StringRef n = FD->getName();
      bool sj = n == "setjmp" || n == "_setjmp" || n == "sigsetjmp" || n == "__sigsetjmp";
      bool lj = n == "longjmp" || n == "_longjmp" || n == "siglongjmp";
      if (sj || lj) add(std::string(sj ? "JS\t" : "JL\t") + name(Cur) + "\t" + bufferIdentity(E->getArg(0)));
    }
    std::string base;
    unsigned nparams = 0;
    bool variadic = false;
    const FunctionProtoType *Proto = nullptr;
    if (FD) {
      base = "p:" + name(FD) + ":";
      nparams = FD->getNumParams();
      variadic = FD->isVariadic();
      Proto = FD->getType()->getAs<FunctionProtoType>();
    } else if (const FunctionType *FT = calleeType(E)) {
      base = "pt:" + mangleType(QualType(FT, 0)) + ":";
      Proto = dyn_cast<FunctionProtoType>(FT);
      nparams = Proto ? Proto->getNumParams() : 0;
      variadic = Proto ? Proto->isVariadic() : true;
    } else {
      return true;
    }
    for (unsigned i = 0; i < E->getNumArgs(); ++i) {
      const Expr *A = E->getArg(i);
      if (i < nparams) {
        QualType PT = FD ? FD->getParamDecl(i)->getType() : Proto->getParamType(i);
        if (isTracked(PT)) flow(A, base + std::to_string(i));
      } else if (variadic) {
        flow(A, FD ? "v:" + name(FD) : std::string("*"));
      }
    }
    // memcpy between a record and untyped memory moves the record's
    // contents through the untyped pointer.
    if (FD && FD->getIdentifier() && E->getNumArgs() >= 2) {
      llvm::StringRef n = FD->getName();
      if (n == "memcpy" || n == "memmove" || n == "__builtin_memcpy" || n == "__builtin_memmove" || n == "bcopy") {
        const Expr *D = E->getArg(n == "bcopy" ? 1 : 0)->IgnoreParenImpCasts(), *S2 = E->getArg(n == "bcopy" ? 0 : 1)->IgnoreParenImpCasts();
        const RecordDecl *RD = pointeeRecord(D->getType()), *RS = pointeeRecord(S2->getType());
        if (RS && holdsFnPointers(RS) && !RD) {
          describe(RS);
          flowOrigin("@rec:" + recordName(RS), D);
        }
        if (RD && holdsFnPointers(RD) && !RS)
          for (const std::string &src : sources(S2)) readAsRecord(src, RD);
        // Untyped to untyped (realloc's copy, buffer shuffles): whatever the
        // source memory held, the destination memory now holds.
        if (!RD && !RS)
          for (const std::string &src : sources(S2))
            for (const std::string &dst : sources(D)) edge(src, dst);
      }
    }
    return true;
  }

  bool VisitReturnStmt(ReturnStmt *S) {
    if (!Cur || !S->getRetValue() || !isTracked(Cur->getReturnType())) return true;
    flow(S->getRetValue(), "r:" + name(Cur));
    return true;
  }

  bool VisitCastExpr(CastExpr *E) {
    const Expr *Sub = E->getSubExpr();
    QualType From = Sub->getType(), To = E->getType();
    if (!isTracked(From)) return true;
    // Read back as a record holding function pointers.
    if (const RecordDecl *R = pointeeRecord(To); R && holdsFnPointers(R) && !isNull(Sub)) {
      for (const std::string &s : sources(Sub)) readAsRecord(s, R);
      return true;
    }
    // Read back as a function pointer.
    if (const FunctionType *FT = fnPtr(To); FT && !isNull(Sub)) {
      std::string ty = mangleType(QualType(FT, 0));
      for (const std::string &s : sources(Sub)) add("SF\t" + s + "\t" + ty);
      return true;
    }
    // Read as `t **`: the memory it points to holds functions of type t.
    if (To->isPointerType()) {
      QualType PT = To->getPointeeType().getCanonicalType();
      if (const FunctionType *FE = fnPtr(PT); FE && !isNull(Sub)) {
        std::string ty = mangleType(QualType(FE, 0));
        for (const std::string &s : sources(Sub)) add("SD\t" + s + "\t" + ty);
      }
    }
    return true;
  }

  bool VisitMemberExpr(MemberExpr *E) {
    // A union's function-pointer member read: whatever any member stored.
    const auto *F = dyn_cast<FieldDecl>(E->getMemberDecl());
    if (!F || !F->getParent()->isUnion()) return true;
    if (const FunctionType *FT = fnPtr(F->getType()))
      add("SF\t" + fieldSlot(F->getParent(), F) + "\t" + mangleType(QualType(FT, 0)));
    return true;
  }

  bool VisitVAArgExpr(VAArgExpr *E) {
    // va_arg reads the variadic arguments of the enclosing function.
    if (Cur && isTracked(E->getType())) VaReads.insert(E);
    return true;
  }

private:
  ASTContext &Ctx;
  std::unique_ptr<MangleContext> MC;
  const FunctionDecl *Cur = nullptr;
  std::set<std::string> Seen;
  std::set<const Expr *> VaReads;
  std::set<const RecordDecl *> Described;
  std::map<const CallExpr *, std::string> Sites;
  unsigned SiteN = 0;

  // A direct call's own result slot, with its arguments recorded once.
  std::string callSite(const CallExpr *C, const FunctionDecl *FD) {
    auto it = Sites.find(C);
    if (it != Sites.end()) return it->second;
    std::string tu = kandeloModuleId().empty() ? "?" : kandeloModuleId();
    std::string id = "rc:" + tu + "#" + std::to_string(SiteN++);
    Sites[C] = id;
    add("SC\t" + id + "\t" + name(FD) + "\t" + (Cur ? name(Cur) : std::string("?")));
    for (unsigned i = 0; i < C->getNumArgs(); ++i) {
      QualType PT = i < FD->getNumParams() ? FD->getParamDecl(i)->getType() : C->getArg(i)->getType();
      if (!isTracked(PT)) continue;
      for (const std::string &src : sources(C->getArg(i))) add("SA\t" + id + "\t" + std::to_string(i) + "\t" + src);
    }
    return id;
  }

  void add(const std::string &line) {
    if (Seen.insert(line).second) kandeloAstFacts() += line + "\n";
  }
  void edge(const std::string &from, const std::string &to) {
    if (!from.empty() && !to.empty() && from != to) add("SE\t" + from + "\t" + to);
  }
  void flow(const Expr *E, const std::string &to) {
    for (const std::string &s : sources(E)) edge(s, to);
  }
  void flowOrigin(const std::string &origin, const Expr *Dst) {
    // memcpy(untyped dst, &record, n): the record's contents now sit in the
    // memory dst points to; model it as the record's pointer flowing there.
    for (const std::string &s : sources(Dst)) edge(origin, s);
  }
  void readAsRecord(const std::string &slot, const RecordDecl *R) {
    describe(R);
    add("SO\t" + slot + "\t" + recordName(R));
  }
  void describe(const RecordDecl *R, int depth = 0) {
    if (!R || depth > 4 || !(R = R->getDefinition()) || !Described.insert(R).second) return;
    for (const FieldDecl *F : R->fields()) {
      QualType T = F->getType().getCanonicalType();
      while (const auto *A = dyn_cast<ArrayType>(T.getTypePtr())) T = A->getElementType().getCanonicalType();
      if (const FunctionType *FT = fnPtr(T)) add("FT\t" + recordName(R) + "\t" + mangleType(QualType(FT, 0)));
      else if (const auto *RT = T->getAs<RecordType>()) {
        add("NR\t" + recordName(R) + "\t" + recordName(RT->getDecl()));
        describe(RT->getDecl(), depth + 1);
      }
    }
  }

  void declareFunction(const FunctionDecl *F) {
    std::string ty = mangleType(F->getType());
    std::string n = name(F);
    for (unsigned i = 0; i < F->getNumParams(); ++i)
      if (isTracked(F->getParamDecl(i)->getType())) add("SL\t" + ty + "\t" + std::to_string(i) + "\t" + n);
    if (isTracked(F->getReturnType())) add("SL\t" + ty + "\tret\t" + n);
  }

  // Untyped: void *, char * (any signedness/cv), or a pointer-sized integer
  // type spelled as one (intptr_t, uintptr_t, size_t, long, ...).
  bool isTracked(QualType T) const {
    T = T.getCanonicalType();
    if (T->isPointerType()) {
      QualType P = T->getPointeeType().getCanonicalType();
      return P->isVoidType() || P->isCharType();
    }
    if (T->isIntegerType() && !T->isBooleanType() && !T->isEnumeralType())
      return Ctx.getTypeSize(T) == Ctx.getTypeSize(Ctx.VoidPtrTy) && !T->isSpecificBuiltinType(BuiltinType::Int) &&
             !T->isSpecificBuiltinType(BuiltinType::UInt);
    return false;
  }

  static const FunctionType *fnPtr(QualType T) {
    T = T.getCanonicalType();
    if (const auto *P = T->getAs<PointerType>()) return P->getPointeeType()->getAs<FunctionType>();
    return nullptr;
  }
  static bool isUnionField(const Expr *L) {
    const auto *M = dyn_cast<MemberExpr>(L);
    const auto *F = M ? dyn_cast<FieldDecl>(M->getMemberDecl()) : nullptr;
    return F && F->getParent()->isUnion();
  }

  const FunctionType *calleeType(const CallExpr *E) const {
    QualType T = E->getCallee()->getType().getCanonicalType();
    if (const auto *P = T->getAs<PointerType>()) T = P->getPointeeType();
    return T->getAs<FunctionType>();
  }

  std::string varSlot(const VarDecl *V) {
    if (const auto *P = dyn_cast<ParmVarDecl>(V)) {
      const auto *F = dyn_cast<FunctionDecl>(P->getDeclContext());
      return F ? "p:" + name(F) + ":" + std::to_string(P->getFunctionScopeIndex()) : "*";
    }
    if (V->hasGlobalStorage() && !V->isStaticLocal()) return "g:" + V->getName().str();
    return "l:" + (Cur ? name(Cur) : std::string("?")) + ":" + V->getName().str();
  }
  std::string fieldSlot(const RecordDecl *R, const FieldDecl *F) {
    if (R->isUnion()) return "f:" + recordName(R) + ".*";
    std::string fn = F->getName().str();
    if (fn.empty()) fn = "#" + std::to_string(F->getFieldIndex());
    return "f:" + recordName(R) + "." + fn;
  }
  // The storage a jmp_buf argument names: a global, a field, a local or a
  // parameter (whose callers decide; treated as unknown by the analysis).
  std::string bufferIdentity(const Expr *E) {
    E = E->IgnoreParenCasts();
    if (const auto *U = dyn_cast<UnaryOperator>(E); U && (U->getOpcode() == UO_AddrOf || U->getOpcode() == UO_Deref))
      E = U->getSubExpr()->IgnoreParenCasts();
    if (const auto *A = dyn_cast<ArraySubscriptExpr>(E)) E = A->getBase()->IgnoreParenCasts();
    if (const auto *D = dyn_cast<DeclRefExpr>(E)) {
      if (const auto *V = dyn_cast<VarDecl>(D->getDecl())) {
        if (isa<ParmVarDecl>(V)) return "*";
        return varSlot(V);
      }
    }
    if (const auto *M = dyn_cast<MemberExpr>(E))
      if (const auto *F = dyn_cast<FieldDecl>(M->getMemberDecl())) return fieldSlot(F->getParent(), F);
    return "*";
  }

  // Where an assignment's left side stores.
  std::string targetSlot(const Expr *L) {
    if (const auto *D = dyn_cast<DeclRefExpr>(L)) {
      if (const auto *V = dyn_cast<VarDecl>(D->getDecl())) return varSlot(V);
      return "";
    }
    if (const auto *M = dyn_cast<MemberExpr>(L)) {
      if (const auto *F = dyn_cast<FieldDecl>(M->getMemberDecl())) return fieldSlot(F->getParent(), F);
      return "";
    }
    // *pp = v, a[i] = v: memory we do not name.
    return "*";
  }

  // Function origins of a function-pointer-typed expression.
  std::vector<std::string> fnOrigins(const Expr *E) {
    if (const FunctionDecl *FD = refFn(E)) return {"@fn:" + name(FD)};
    if (const FunctionType *FT = fnPtr(E->IgnoreParenImpCasts()->getType())) return {"@ty:" + mangleType(QualType(FT, 0))};
    return {"*"};
  }

  // Where an untyped value comes from: slots and origins.
  std::vector<std::string> sources(const Expr *E, int depth = 0) {
    if (!E || depth > 16) return {"*"};
    E = E->IgnoreParens();
    if (isNull(E)) return {};
    // A compile-time constant (offsetof, sizeof arithmetic, enumerators)
    // carries no object.
    if (!E->isValueDependent() && E->getType()->isIntegerType() && E->isEvaluatable(Ctx)) return {};
    if (const auto *C = dyn_cast<CastExpr>(E)) {
      const Expr *Sub = C->getSubExpr();
      QualType From = Sub->getType();
      if (const RecordDecl *R = pointeeRecord(From)) {
        if (!holdsFnPointers(R)) return {};
        describe(R);
        return {"@rec:" + recordName(R)};
      }
      if (From->isFunctionType() || fnPtr(From)) return fnOrigins(Sub);
      if (isTracked(From)) return sources(Sub, depth + 1);
      if (From->isIntegerType() || From->isPointerType()) {
        // A plain int or a pointer to data without functions carries no
        // tracked origin unless it was itself derived from one.
        if (From->isIntegerType() && !isa<IntegerLiteral>(Sub->IgnoreParenCasts())) return sources(Sub, depth + 1);
        return {};
      }
      return {};
    }
    if (const auto *D = dyn_cast<DeclRefExpr>(E)) {
      if (const auto *V = dyn_cast<VarDecl>(D->getDecl())) return {varSlot(V)};
      return {};
    }
    if (const auto *M = dyn_cast<MemberExpr>(E)) {
      if (const auto *F = dyn_cast<FieldDecl>(M->getMemberDecl())) return {fieldSlot(F->getParent(), F)};
      return {"*"};
    }
    if (const auto *C = dyn_cast<CallExpr>(E)) {
      // ISO C allocation semantics: malloc/calloc/aligned_alloc return a
      // new object, holding nothing; realloc returns the old object's
      // contents. Allocators compute their result from internal metadata,
      // which the slot model would otherwise read as unknown memory.
      if (const FunctionDecl *FD = C->getDirectCallee(); FD && FD->getIdentifier()) {
        llvm::StringRef n = FD->getName();
        if (n == "malloc" || n == "calloc" || n == "aligned_alloc" || n == "__builtin_malloc" || n == "__builtin_calloc")
          return {};
        if ((n == "realloc" || n == "reallocarray") && C->getNumArgs() >= 1) return sources(C->getArg(0), depth + 1);
      }
      if (const FunctionDecl *FD = C->getDirectCallee();
          FD && (FD->getOverloadedOperator() == OO_New || FD->getOverloadedOperator() == OO_Array_New))
        return {};
      if (isa<CXXNewExpr>(E)) return {};
      if (const FunctionDecl *FD = C->getDirectCallee()) return {callSite(C, FD)};
      if (const FunctionType *FT = calleeType(C)) return {"rt:" + mangleType(QualType(FT, 0))};
      return {"*"};
    }
    if (const auto *B = dyn_cast<BinaryOperator>(E)) {
      if (B->getOpcode() == BO_Comma) return sources(B->getRHS(), depth + 1);
      // Pointer +/- integer points into the pointer's object; the integer
      // operand does not carry one.
      if (B->isAdditiveOp() && B->getLHS()->getType()->isPointerType() && B->getRHS()->getType()->isIntegerType())
        return sources(B->getLHS(), depth + 1);
      if (B->isAdditiveOp() && B->getRHS()->getType()->isPointerType() && B->getLHS()->getType()->isIntegerType())
        return sources(B->getRHS(), depth + 1);
      if (B->isAdditiveOp() || B->isBitwiseOp() || B->getOpcode() == BO_Assign) {
        std::vector<std::string> v = sources(B->getLHS(), depth + 1), w = sources(B->getRHS(), depth + 1);
        v.insert(v.end(), w.begin(), w.end());
        return v;
      }
      return {};
    }
    if (const auto *Cond = dyn_cast<AbstractConditionalOperator>(E)) {
      std::vector<std::string> v = sources(Cond->getTrueExpr(), depth + 1), w = sources(Cond->getFalseExpr(), depth + 1);
      v.insert(v.end(), w.begin(), w.end());
      return v;
    }
    if (isa<VAArgExpr>(E)) return {Cur ? "v:" + name(Cur) : std::string("*")};
    if (isa<IntegerLiteral>(E) || isa<CharacterLiteral>(E) || isa<StringLiteral>(E) || isa<SizeOfPackExpr>(E) ||
        isa<UnaryExprOrTypeTraitExpr>(E))
      return {};
    if (const auto *U = dyn_cast<UnaryOperator>(E)) {
      // &x of untyped storage, or arithmetic on an untyped value.
      if (U->getOpcode() == UO_AddrOf) return {};
      if (U->isIncrementDecrementOp() || U->getOpcode() == UO_Minus || U->getOpcode() == UO_Not || U->getOpcode() == UO_Plus)
        return sources(U->getSubExpr(), depth + 1);
    }
    // *pp, a[i], statement expressions, ...: memory we do not name.
    return {"*"};
  }

  static const FunctionDecl *refFn(const Expr *E) {
    E = E->IgnoreParenCasts();
    if (const auto *U = dyn_cast<UnaryOperator>(E); U && U->getOpcode() == UO_AddrOf) E = U->getSubExpr()->IgnoreParenCasts();
    if (const auto *D = dyn_cast<DeclRefExpr>(E)) return dyn_cast<FunctionDecl>(D->getDecl());
    if (const auto *M = dyn_cast<MemberExpr>(E)) return dyn_cast<FunctionDecl>(M->getMemberDecl());
    return nullptr;
  }
  static bool isNull(const Expr *E) {
    E = E->IgnoreParenCasts();
    return isa<CXXNullPtrLiteralExpr>(E) || isa<GNUNullExpr>(E) ||
           (isa<IntegerLiteral>(E) && cast<IntegerLiteral>(E)->getValue() == 0);
  }
  std::string mangleType(QualType T) {
    std::string s;
    llvm::raw_string_ostream os(s);
    MC->mangleCanonicalTypeName(T.getCanonicalType(), os);
    return s;
  }
  std::string name(const FunctionDecl *FD) {
    if (isa<CXXConstructorDecl>(FD) || isa<CXXDestructorDecl>(FD)) return qualifiedName(FD);
    std::string s;
    if (MC->shouldMangleDeclName(FD)) {
      llvm::raw_string_ostream os(s);
      MC->mangleName(GlobalDecl(FD), os);
      return llvm::demangle(s);
    }
    return FD->getName().str();
  }
};

// Warns about an explicit function-pointer cast after which a call traps.
// A WebAssembly call through a function pointer (call_indirect) traps when
// the called function's Wasm signature, the number and value types of its
// parameters and results, is not the one the call site expects. Clang's
// -Wcast-function-type-strict compares C types, and C types that differ
// often lower to the same signature: every pointer is one i32 on wasm32, so
// `void (*)(X509 *)` and `void (*)(void *)` call the same way. It also
// warns on `void (*)(void)`, which C programs use as a generic function
// pointer type that they cast back before calling. In OpenSSL's build those
// two account for all of about 686,000 warnings, and none could trap.
//
// This check compares the signatures clang itself gives the two function
// types for this target (its CodeGen ABI lowering, so struct, varargs and
// 64-bit arguments lower as they do in the object file). It warns when the
// cast names a function, even through other casts (a handler that takes
// nothing, registered where it is called with arguments), and when it
// converts between two non-generic function-pointer types whose signatures
// differ. A cast to or from
// `void (*)(void)` or an unprototyped type stores a function generically;
// whether the program later casts it back to the right type is beyond a
// single cast, except for a generic parameter (checkPassedFunctions).
//
// The warning belongs to clang's -Wcast-function-type-mismatch group, so
// `-Wno-cast-function-type-mismatch` and `-Werror=...` control it as usual.
struct WasmCastDiags {
  unsigned NamedFn, Converted, PassedFn, CastHere, Variadic;

  // Registers the warnings, then applies the command line's warning options
  // again. WHY: clang applies -W options when it creates the diagnostics
  // engine, before plugins exist, so -Wno-error=cast-function-type-mismatch
  // (which the SDK passes) and -Werror=... would not reach a warning
  // registered later. This runs before parsing, so `#pragma clang
  // diagnostic` still applies on top.
  static WasmCastDiags create(CompilerInstance &CI) {
    DiagnosticsEngine &Diags = CI.getDiagnostics();
    using Desc = DiagnosticIDs::CustomDiagDesc;
    auto id = [&](const char *Text) {
      return Diags.getDiagnosticIDs()->getCustomDiagID(Desc(diag::Severity::Warning, Text, DiagnosticIDs::CLASS_WARNING,
                                                            false, false, diag::Group::CastFunctionTypeMismatch));
    };
    WasmCastDiags D{
        id("calling %1 through %0 traps on WebAssembly: %1 has signature %2, but the call uses %3"),
        id("calling a function of type %0 through %1 traps on WebAssembly: it has signature %2, but the call "
           "uses %3"),
        id("calling %0 through %2 traps on WebAssembly: %1 calls this parameter as %2, but %0 has signature %3 and "
           "the call uses %4"),
        Diags.getCustomDiagID(DiagnosticsEngine::Note, "the parameter is called as %0 here"),
        id("calling variadic function %1 through %0 passes the wrong arguments on WebAssembly: the call does not "
           "know that %1 takes its variable arguments through a pointer"),
    };
    ProcessWarningOptions(Diags, CI.getDiagnosticOpts(), CI.getVirtualFileSystem(), /*ReportDiags=*/false);
    return D;
  }
};

class WasmSignatureCasts : public RecursiveASTVisitor<WasmSignatureCasts> {
public:
  WasmSignatureCasts(const CompilerInstance &CI, ASTContext &C, const WasmCastDiags &IDs)
      : Ctx(C), Diags(C.getDiagnostics()), Gen(CreateLLVMCodeGen(CI, "kandelo-wasm-signatures", LLVM)),
        NamedFn(IDs.NamedFn), Converted(IDs.Converted), PassedFn(IDs.PassedFn), CastHere(IDs.CastHere),
        Variadic(IDs.Variadic) {
    Gen->Initialize(C);
  }

  bool VisitExplicitCastExpr(ExplicitCastExpr *E) {
    // An unprototyped call passes every argument directly, and printf's Wasm
    // type, (i32, i32) -> i32, is also that of a function with two such
    // parameters. The call therefore cannot tell at run time either
    // (ExtraArgumentsPass). Clang rejects this conversion without a cast.
    if (const auto *P = E->getType().getCanonicalType()->getAs<PointerType>();
        P && isa<FunctionNoProtoType>(P->getPointeeType().getCanonicalType()))
      if (const FunctionDecl *FD = designated(E->getSubExpr()); FD && FD->isVariadic())
        Diags.Report(E->getBeginLoc(), Variadic) << E->getType() << FD;
    const FunctionProtoType *To = callable(E->getType());
    if (!To || isGeneric(To)) return true;
    std::optional<std::string> Call = signature(To);
    if (!Call) return true;
    const Expr *Sub = E->getSubExpr();
    if (const FunctionDecl *FD = designated(Sub)) {
      // The function itself: its declared type is the one it is called by.
      const auto *Own = FD->getType()->getAs<FunctionProtoType>();
      std::optional<std::string> Has = Own ? signature(Own) : std::nullopt;
      if (Has && traps(*Has, *Call)) Diags.Report(E->getBeginLoc(), NamedFn) << E->getType() << FD << *Has << *Call;
      return true;
    }
    const FunctionProtoType *From = callable(Sub->getType());
    if (!From) return true;
    if (isGeneric(From)) {
      if (const auto *D = dyn_cast<DeclRefExpr>(Sub->IgnoreParenImpCasts()))
        if (const auto *P = dyn_cast<ParmVarDecl>(D->getDecl())) ParamCasts[P].push_back(E);
      return true;
    }
    std::optional<std::string> Has = signature(From);
    if (Has && traps(*Has, *Call)) Diags.Report(E->getBeginLoc(), Converted) << Sub->getType() << E->getType() << *Has << *Call;
    return true;
  }

  // Records the functions this file passes to each parameter.
  bool VisitCallExpr(CallExpr *E) {
    const FunctionDecl *Callee = E->getDirectCallee();
    if (!Callee) return true;
    for (unsigned i = 0; i < E->getNumArgs() && i < Callee->getNumParams(); ++i)
      if (const FunctionDecl *FD = designated(E->getArg(i)))
        Passed[{Callee->getCanonicalDecl(), i}].push_back({E->getArg(i), FD});
    return true;
  }

  // A generic parameter cast to one function type before every call holds
  // functions of that type: SDL2's test harness takes its timeout handler as
  // `void (*)(void)` and registers it as an `SDL_TimerCallback`, which is
  // called with two arguments. A function this file passes there must have
  // that type's signature. A parameter cast to several types, as libffi's
  // dispatch casts its `void (*)(void)` by a runtime signature, is not
  // judged.
  void checkPassedFunctions() {
    for (const auto &[P, Casts] : ParamCasts) {
      QualType To = Casts.front()->getType().getCanonicalType();
      if (llvm::any_of(Casts, [&](const ExplicitCastExpr *C) { return C->getType().getCanonicalType() != To; }))
        continue;
      const auto *Fn = dyn_cast<FunctionDecl>(P->getDeclContext());
      auto It = Fn ? Passed.find({Fn->getCanonicalDecl(), P->getFunctionScopeIndex()}) : Passed.end();
      if (It == Passed.end()) continue;
      std::optional<std::string> Call = signature(callable(To));
      if (!Call) continue;
      for (const auto &[Arg, FD] : It->second) {
        const auto *Own = FD->getType()->getAs<FunctionProtoType>();
        std::optional<std::string> Has = Own ? signature(Own) : std::nullopt;
        if (!Has || !traps(*Has, *Call)) continue;
        Diags.Report(Arg->getBeginLoc(), PassedFn) << FD << Fn << Casts.front()->getType() << *Has << *Call;
        Diags.Report(Casts.front()->getBeginLoc(), CastHere) << Casts.front()->getType();
      }
    }
  }

private:
  ASTContext &Ctx;
  DiagnosticsEngine &Diags;
  llvm::LLVMContext LLVM;
  std::unique_ptr<CodeGenerator> Gen;
  unsigned NamedFn, Converted, PassedFn, CastHere, Variadic;
  std::map<const ParmVarDecl *, std::vector<const ExplicitCastExpr *>> ParamCasts;
  std::map<std::pair<const FunctionDecl *, unsigned>, std::vector<std::pair<const Expr *, const FunctionDecl *>>>
      Passed;

  // The prototyped function type a value of type T calls, if any. Member
  // function pointers are not Wasm table calls.
  static const FunctionProtoType *callable(QualType T) {
    T = T.getCanonicalType();
    if (T->isDependentType()) return nullptr;
    // A cast to a function reference has the function type itself.
    if (const auto *P = T->getAs<PointerType>()) T = P->getPointeeType();
    return T->getAs<FunctionProtoType>();
  }

  // `void (*)(void)`: the type C code stores any function pointer as.
  static bool isGeneric(const FunctionProtoType *T) {
    return T->getNumParams() == 0 && !T->isVariadic() && T->getReturnType()->isVoidType();
  }

  // The function E names, looking through parentheses, `&` and casts.
  static const FunctionDecl *designated(const Expr *E) {
    for (;;) {
      E = E->IgnoreParenCasts();
      const auto *U = dyn_cast<UnaryOperator>(E);
      if (!U || U->getOpcode() != UO_AddrOf) break;
      E = U->getSubExpr();
    }
    if (const auto *D = dyn_cast<DeclRefExpr>(E)) return dyn_cast<FunctionDecl>(D->getDecl());
    if (const auto *M = dyn_cast<MemberExpr>(E)) {
      const auto *MD = dyn_cast<CXXMethodDecl>(M->getMemberDecl());
      return MD && MD->isStatic() ? MD : nullptr;
    }
    return nullptr;
  }

  // "(i32, i64) -> f64": the Wasm signature of a free function of type T,
  // as clang lowers it for this target, or nothing if it can't be lowered
  // here (an incomplete or dependent type).
  std::optional<std::string> signature(const FunctionProtoType *T) {
    if (T->isDependentType() || !lowerable(T->getReturnType(), true)) return std::nullopt;
    for (QualType P : T->param_types())
      if (!lowerable(P, false)) return std::nullopt;
    CanQual<FunctionProtoType> Can = Ctx.getCanonicalType(QualType(T, 0)).getAs<FunctionProtoType>();
    const CodeGen::CGFunctionInfo &FI = CodeGen::arrangeFreeFunctionType(Gen->CGM(), Can);
    const llvm::DataLayout &DL = Gen->GetModule()->getDataLayout();
    const char *Ptr = DL.getPointerSizeInBits() == 64 ? "i64" : "i32";
    std::vector<std::string> Params, Results;
    bool ok = true;
    const CodeGen::ABIArgInfo &Ret = FI.getReturnInfo();
    if (Ret.isIndirect() || Ret.isIndirectAliased()) Params.push_back(Ptr);
    else lower(Ret, Results, DL, ok);
    for (const CodeGen::CGFunctionInfoArgInfo &A : FI.arguments()) {
      if (A.info.isIndirect() || A.info.isIndirectAliased()) Params.push_back(Ptr);
      else lower(A.info, Params, DL, ok);
    }
    // Wasm passes the variable arguments in memory, through one pointer.
    if (FI.isVariadic()) Params.push_back(Ptr);
    if (!ok) return std::nullopt;
    return "(" + llvm::join(Params, ", ") + ") -> " + (Results.empty() ? "()" : llvm::join(Results, ", "));
  }

  // Does calling a function of signature Has as Call trap? With
  // --kandelo-callback-casts, extra arguments are dropped, and a call that
  // expects no result takes a function with any (ExtraArgumentsPass). A call
  // may also ignore a result it expects, but the cast cannot tell.
  static bool traps(llvm::StringRef Has, llvm::StringRef Call) {
    if (Has == Call) return false;
    if (!callbackCasts()) return true;
    auto [HasParams, HasResult] = Has.split(") -> ");
    auto [CallParams, CallResult] = Call.split(") -> ");
    if (CallResult != "()" && CallResult != HasResult) return true;
    if (!CallParams.consume_front(HasParams)) return true;
    return !(CallParams.empty() || HasParams == "(" || CallParams.starts_with(","));
  }

  bool lowerable(QualType T, bool Result) const {
    if (T->isDependentType()) return false;
    if (T->isVoidType()) return Result;
    return !T->isIncompleteType();
  }

  static void lower(const CodeGen::ABIArgInfo &I, std::vector<std::string> &Out, const llvm::DataLayout &DL, bool &ok) {
    if (I.isIgnore()) return;
    if (I.isDirect() || I.isExtend()) return values(I.getCoerceToType(), Out, DL, ok);
    if (I.isCoerceAndExpand()) return values(I.getUnpaddedCoerceAndExpandType(), Out, DL, ok);
    ok = false;
  }

  static void values(llvm::Type *T, std::vector<std::string> &Out, const llvm::DataLayout &DL, bool &ok) {
    if (!T || T->isVoidTy()) return;
    if (auto *S = dyn_cast<llvm::StructType>(T)) {
      for (llvm::Type *E : S->elements()) values(E, Out, DL, ok);
    } else if (auto *A = dyn_cast<llvm::ArrayType>(T)) {
      for (uint64_t i = 0; i < A->getNumElements(); ++i) values(A->getElementType(), Out, DL, ok);
    } else if (T->isPointerTy()) {
      Out.push_back(DL.getPointerSizeInBits() == 64 ? "i64" : "i32");
    } else if (T->isIntegerTy()) {
      unsigned W = T->getIntegerBitWidth();
      for (unsigned i = 0; i < (W + 63) / 64 && W > 32; ++i) Out.push_back("i64");
      if (W <= 32) Out.push_back("i32");
    } else if (T->isFloatTy()) {
      Out.push_back("f32");
    } else if (T->isDoubleTy()) {
      Out.push_back("f64");
    } else if (T->isFP128Ty()) {
      Out.insert(Out.end(), {"i64", "i64"});
    } else if (T->isVectorTy() && DL.getTypeSizeInBits(T) == 128) {
      Out.push_back("v128");
    } else {
      ok = false;
    }
  }
};

// The main file's name as __FILE__ would spell it: the longest matching
// -fmacro-prefix-map / -ffile-prefix-map entry applied. WHY: the name is
// written into the object (M line, call-site ids), and the SDK maps build
// directories to stable paths so objects do not depend on where they were
// built.
std::string remappedMainFile(const CompilerInstance &CI, const SourceManager &SM) {
  OptionalFileEntryRef FE = SM.getFileEntryRefForID(SM.getMainFileID());
  if (!FE) return "?";
  llvm::SmallString<256> Path(FE->getName());
  CI.getLangOpts().remapPathPrefix(Path);
  return std::string(Path);
}

class Consumer : public ASTConsumer {
public:
  Consumer(bool Relaxed, const CompilerInstance &CI, WasmCastDiags CastDiags)
      : Relaxed(Relaxed), CI(CI), CastDiags(CastDiags) {}
  void HandleTranslationUnit(ASTContext &C) override {
    // One process may compile several translation units (`clang -c a.c b.c`
    // runs cc1 in-process per file): start from nothing, so a unit whose
    // code generation never ran (-fsyntax-only, an error) leaks nothing.
    kandeloAstFacts().clear();
    kandeloExtraArgumentCalls().clear();
    kandeloModuleId() = remappedMainFile(CI, C.getSourceManager());
    kandeloRecordPathOptions().MacroPrefixMap = C.getLangOpts().MacroPrefixMap;
    kandeloOtherSanitizers() = static_cast<bool>(CI.getLangOpts().Sanitize.Mask & ~SanitizerKind::CFIICall);
    // AL: this translation unit was compiled with -fno-strict-aliasing, so
    // reading a struct through an unrelated struct type is defined here and
    // the analysis must keep such read-backs (SO/SD) from this unit.
    if (Relaxed) kandeloAstFacts() += "AL\trelaxed\n";
    Visitor V(C);
    V.TraverseDecl(C.getTranslationUnitDecl());
    SlotVisitor SV(C);
    SV.TraverseDecl(C.getTranslationUnitDecl());
    // Lowering types after an error could meet declarations clang rejected.
    if (!C.getDiagnostics().hasUncompilableErrorOccurred()) {
      WasmSignatureCasts W(CI, C, CastDiags);
      W.TraverseDecl(C.getTranslationUnitDecl());
      W.checkPassedFunctions();
    }
  }

private:
  bool Relaxed;
  const CompilerInstance &CI;
  WasmCastDiags CastDiags;
};

class Action : public PluginASTAction {
protected:
  std::unique_ptr<ASTConsumer> CreateASTConsumer(CompilerInstance &CI, llvm::StringRef) override {
#ifdef KANDELO_CALLTYPES_STATIC
    // Compiled into clang (Kandelo's own clang cannot load the plugin
    // library, so there is no -fpass-plugin): activating this action
    // schedules the LLVM half too. Clang applies these callbacks right after
    // -fpass-plugin plugins (clang/lib/CodeGen/BackendUtil.cpp), so the
    // passes run exactly where the library's would.
    CI.getCodeGenOpts().PassBuilderCallbacks.push_back(kandeloRegisterCallTypesPasses);
#endif
    return std::make_unique<Consumer>(static_cast<bool>(CI.getCodeGenOpts().RelaxedAliasing), CI,
                                      WasmCastDiags::create(CI));
  }
  bool ParseArgs(const CompilerInstance &CI, const std::vector<std::string> &Args) override {
    callbackCasts() = false;
    for (const std::string &A : Args) {
      if (A != "callback-casts") {
        CI.getDiagnostics().Report(diag::err_drv_unsupported_option_argument) << "-plugin-arg-kandelo-fncasts" << A;
        return false;
      }
      callbackCasts() = true;
    }
    return true;
  }
  // Before the main action, so the facts exist when code generation runs the
  // LLVM pass that writes the section.
  ActionType getActionType() override { return AddBeforeMainAction; }
};

} // namespace

static FrontendPluginRegistry::Add<Action> X("kandelo-fncasts", "record type-unsafe function pointer conversions");
