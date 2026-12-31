#include "kandelo-node/engine-process.h"

#include <algorithm>
#include <atomic>
#include <charconv>
#include <cstdint>
#include <cctype>
#include <cstdio>
#include <mutex>
#include <string>
#include <string_view>
#include <thread>

#include "mozilla/RandomNum.h"
#include "js/BuildId.h"
#include "js/friend/StackLimits.h"
#include "js/Initialization.h"
#include "js/Context.h"
#include "js/ContextOptions.h"
#include "js/GCAPI.h"
#include "js/MemoryCallbacks.h"
#include "jsapi.h"
#include "kandelo-node/engine-native-api.h"
#include "kandelo-node/engine-checks.h"
#include "kandelo-node/engine-build-identity.h"

namespace v8 {
namespace {
// Node uses a tighter frame ceiling for heap-backed interpreter recursion.
// The native stack quota still governs native frames independently.
constexpr size_t kNodeInterpreterFrameBudget = 48 * 1024;

enum class ProcessPhase { Fresh, Starting, Running, Disposed };
struct EngineProcess {
  std::mutex mutex;
  ProcessPhase phase=ProcessPhase::Fresh;
  Platform* platform=nullptr;
  std::atomic<EntropySource> entropy{nullptr};
  size_t contexts=0,owners=0;
  bool firstContextCreated=false;
  bool requireSynchronousArrayBufferSweeping = false;
  bool freezeFlagsAfterInit=true,flagsFrozen=false;
  std::atomic<bool> sourcePhaseImports{false},abortOnUncaught{false},exposeGc{false};
  std::atomic<bool> immutableArrayBuffers{false};
  std::atomic<uint32_t> externalMemoryReasonableGiB{32};
  // V8's --stack-trace-limit: each new context's initial Error.stackTraceLimit.
  std::atomic<int32_t> stackTraceLimit{10};
  // V8's --max-old-space-size, in MiB; zero keeps the isolate's constraints.
  std::atomic<uint64_t> maxOldSpaceMiB{0};
  // V8's --max-semi-space-size, in MiB; zero keeps the isolate's constraints.
  std::atomic<uint64_t> maxSemiSpaceMiB{0};
  // V8's --stack-size, in KiB: the native stack an isolate's JavaScript may
  // use when its constraints set no stack limit. V8's default is 984 KiB
  // (V8_DEFAULT_STACK_SIZE_KB, just under Windows' 1 MiB main-thread stack).
  std::atomic<uint64_t> stackSizeKiB{984};
  std::thread::id foreground;
};
EngineProcess& Process(){
  // Native metadata remains resident through late static destruction, like
  // registered embedder type IDs. It owns no JS roots or native resources.
  static auto* process=new EngineProcess;return *process;
}
// No realm, Environment, JS root or engine context is required. The original
// Node callback is process-resident and already owns the OS/failure policy.
bool NativeEntropy(unsigned char* bytes,size_t length){
  auto source=Process().entropy.load(std::memory_order_acquire);CHECK(source);
  CHECK(source(bytes,length));return true;
}
bool NativeBuildId(JS::BuildIdCharVector* output){
  return output->append(kandelo::node::cache::kBuildId,
      sizeof(kandelo::node::cache::kBuildId)-1);
}
bool ApplyEngineOption(std::string_view input){
  std::string normalized(input);
  const auto equals=normalized.find('=');
  for(size_t index=0;index<(equals==std::string::npos?normalized.size():equals);++index)
    if(normalized[index]=='_')normalized[index]='-';
  const std::string_view option(normalized);
  auto& process=Process();std::lock_guard lock(process.mutex);
  if(option=="--help"){
    std::printf("SpiderMonkey %s engine options:\n"
        "  --harmony-import-attributes (standard syntax, always enabled)\n"
        "  --[no-]js-source-phase-imports\n"
        "  --[no-]js-immutable-arraybuffer\n"
        "  --[no-]freeze-flags-after-init\n"
        "  --[no-]abort-on-uncaught-exception\n"
        "  --[no-]expose-gc\n"
        "  --no-concurrent-array-buffer-sweeping\n"
        "  --external-memory-max-reasonable-size=<GiB> (0 disables the check)\n"
        "  --stack-trace-limit=<frames> (initial Error.stackTraceLimit)\n"
        "  --max-old-space-size=<MiB> (garbage-collected heap limit)\n"
        "  --max-semi-space-size=<MiB> (young generation limit, as in V8)\n"
        "  --stack-size=<KiB> (native stack for JavaScript, default 984)\n",
        JS_GetImplementationVersion());
    return true;
  }
  const bool source=option=="--js-source-phase-imports"||option=="--no-js-source-phase-imports";
  const bool immutable = option == "--js-immutable-arraybuffer" ||
                         option == "--no-js-immutable-arraybuffer";
  const bool freeze=option=="--freeze-flags-after-init"||option=="--no-freeze-flags-after-init";
  const bool abort=option=="--abort-on-uncaught-exception"||option=="--no-abort-on-uncaught-exception";
  const bool expose=option=="--expose-gc"||option=="--no-expose-gc";
  const bool synchronousArrayBufferSweeping = option == "--no-concurrent-array-buffer-sweeping";
  constexpr std::string_view external="--external-memory-max-reasonable-size=";
  uint32_t limit=0;const bool memory=option.starts_with(external);
  if(memory){
    const auto value=option.substr(external.size());
    auto parsed=std::from_chars(value.data(),value.data()+value.size(),limit);
    if(parsed.ec!=std::errc()||parsed.ptr!=value.data()+value.size())return false;
  }
  // Node passes an explicit --stack-trace-limit to V8 as well as keeping it
  // (node_options-inl.h), and the test runner gives it to every child.
  constexpr std::string_view frames="--stack-trace-limit=";
  int32_t stackTraceLimit=0;const bool stackLimit=option.starts_with(frames);
  if(stackLimit){
    const auto value=option.substr(frames.size());
    auto parsed=std::from_chars(value.data(),value.data()+value.size(),stackTraceLimit);
    if(parsed.ec!=std::errc()||parsed.ptr!=value.data()+value.size())return false;
  }
  // Build tools set the heap ceiling through NODE_OPTIONS. As in V8, the
  // flag overrides the isolate's resource constraints (Heap::ConfigureHeap).
  constexpr std::string_view oldSpace="--max-old-space-size=";
  uint64_t oldSpaceMiB=0;const bool heapLimit=option.starts_with(oldSpace);
  if(heapLimit){
    const auto value=option.substr(oldSpace.size());
    auto parsed=std::from_chars(value.data(),value.data()+value.size(),oldSpaceMiB);
    if(parsed.ec!=std::errc()||parsed.ptr!=value.data()+value.size())return false;
  }
  // Node accepts V8's young-generation size in NODE_OPTIONS as well. Zero
  // means the default, as in V8.
  constexpr std::string_view semiSpace="--max-semi-space-size=";
  uint64_t semiSpaceMiB=0;const bool youngLimit=option.starts_with(semiSpace);
  if(youngLimit){
    const auto value=option.substr(semiSpace.size());
    auto parsed=std::from_chars(value.data(),value.data()+value.size(),semiSpaceMiB);
    if(parsed.ec!=std::errc()||parsed.ptr!=value.data()+value.size())return false;
  }
  // Node documents --stack-size for programs that recurse deeply, and its
  // tests raise it. As in V8, it sizes the stack the engine lets JavaScript
  // use; a size beyond the thread's real stack overflows that stack instead.
  constexpr std::string_view stackSize="--stack-size=";
  uint64_t stackSizeKiB=0;const bool stackQuota=option.starts_with(stackSize);
  if(stackQuota){
    const auto value=option.substr(stackSize.size());
    auto parsed=std::from_chars(value.data(),value.data()+value.size(),stackSizeKiB);
    if(parsed.ec!=std::errc()||parsed.ptr!=value.data()+value.size())return false;
  }
  // Node explicitly enables standard import attributes during ordinary startup.
  // ESR153 parses them unconditionally (Parser::importDeclaration/withClause),
  // so enabling this syntax needs no alternate parser or source rewriting.
  const bool importAttributes=option=="--harmony-import-attributes";
  // Ordinary startup still asks V8 to rehash restored snapshot hash tables.
  // This runtime constructs a fresh heap, so there are no restored tables to
  // rehash. Actual snapshot creation/restoration remains explicitly rejected.
  const bool freshHeapRehash=option=="--rehash-snapshot"||option=="--no-rehash-snapshot";
  if (!source && !freeze && !memory && !abort && !expose && !importAttributes &&
      !freshHeapRehash && !immutable && !synchronousArrayBufferSweeping && !stackLimit && !heapLimit && !youngLimit && !stackQuota) return false;
  CHECK(!process.flagsFrozen);
  if (immutable) {
    process.immutableArrayBuffers.store(option == "--js-immutable-arraybuffer", std::memory_order_release);
  }
  if (synchronousArrayBufferSweeping) process.requireSynchronousArrayBufferSweeping = true;
  if(abort)process.abortOnUncaught.store(option=="--abort-on-uncaught-exception",std::memory_order_release);
  if(expose)process.exposeGc.store(option=="--expose-gc",std::memory_order_release);
  if(source)process.sourcePhaseImports.store(option=="--js-source-phase-imports",std::memory_order_release);
  if(freeze)process.freezeFlagsAfterInit=option=="--freeze-flags-after-init";
  if(memory)process.externalMemoryReasonableGiB.store(limit,std::memory_order_release);
  if(stackLimit)process.stackTraceLimit.store(stackTraceLimit,std::memory_order_release);
  if(heapLimit)process.maxOldSpaceMiB.store(oldSpaceMiB,std::memory_order_release);
  if(youngLimit)process.maxSemiSpaceMiB.store(semiSpaceMiB,std::memory_order_release);
  if(stackQuota)process.stackSizeKiB.store(stackSizeKiB,std::memory_order_release);
  return true;
}
}
const char* V8::GetVersion(){return JS_GetImplementationVersion();}
void V8::SetFlagsFromCommandLine(int* argc,char** argv,bool remove){
  CHECK(argc&&*argc>=0&&(!*argc||argv));int remaining=*argc?1:0;
  for(int index=1;index<*argc;++index){
    const bool consumed=argv[index]&&ApplyEngineOption(argv[index]);
    if(!consumed||!remove)argv[remaining++]=argv[index];
  }
  if(remove){for(int index=remaining;index<*argc;++index)argv[index]=nullptr;*argc=remaining;}
}
void V8::SetFlagsFromString(const char* flags){CHECK(flags);SetFlagsFromString(flags,std::strlen(flags));}
void V8::SetFlagsFromString(const char* flags,size_t length){
  CHECK(flags||!length);const std::string_view input(flags?flags:"",length);
  size_t cursor=0;
  while(cursor<input.size()){
    while(cursor<input.size()&&std::isspace(static_cast<unsigned char>(input[cursor])))++cursor;
    const size_t start=cursor;
    while(cursor<input.size()&&!std::isspace(static_cast<unsigned char>(input[cursor])))++cursor;
    if(cursor>start&&!ApplyEngineOption(input.substr(start,cursor-start)))
      std::fprintf(stderr,"SpiderMonkey: unsupported engine option: %.*s\n",int(cursor-start),input.data()+start);
  }
}
void V8::SetEntropySource(EntropySource source){
  auto& process=Process();std::lock_guard lock(process.mutex);
  CHECK(process.phase==ProcessPhase::Fresh);CHECK(source);
  process.entropy.store(source,std::memory_order_release);
  // MFBT seed requests now enter the original native Node callback, including
  // requests made during JS_Init before a runtime/Environment exists.
  mozilla::SetRandomBytesSource(NativeEntropy);
}
void V8::InitializePlatform(Platform* platform){
  auto& process=Process();std::lock_guard lock(process.mutex);
  CHECK(process.phase==ProcessPhase::Fresh&&platform&&!process.platform);
  process.platform=platform;
}
Platform* V8::GetCurrentPlatform(){
  auto& process=Process();std::lock_guard lock(process.mutex);return process.platform;
}
bool V8::Initialize(){
  auto& process=Process();std::lock_guard lock(process.mutex);
  if(process.phase==ProcessPhase::Running)return true;
  CHECK(process.phase==ProcessPhase::Fresh&&process.platform);
  CHECK(process.entropy.load(std::memory_order_acquire));
  CHECK(!JS_IsInitialized());
  // Resident before the first runtime and valid through late destruction.
  // SpiderMonkey adds its own pointer-size/endianness/runtime-format bytes.
  // The generic engine hook owns no Node state. This existing resident native
  // logger remains valid before Environment creation and after its disposal.
  JS::SetNativeExecutionFatalHandler(kandelo_v8_graceful_fatal);
  bridge::RegisterNativeBufferOwnerFactory();
  JS::SetProcessBuildIdOp(NativeBuildId);
  JS::SetProcessLargeAllocationFailureCallback(bridge::CollectForLargeAllocation);
  process.phase=ProcessPhase::Starting;process.foreground=std::this_thread::get_id();
  if(const char* diagnostic=JS_InitWithFailureDiagnostic())
    kandelo_v8_graceful_fatal(diagnostic);
  process.flagsFrozen=process.freezeFlagsAfterInit;
  process.phase=ProcessPhase::Running;return true;
}
bool V8::Dispose(){
  auto& process=Process();std::lock_guard lock(process.mutex);
  if(process.phase==ProcessPhase::Fresh||process.phase==ProcessPhase::Disposed)return true;
  CHECK(process.phase==ProcessPhase::Running);
  CHECK(process.foreground==std::this_thread::get_id());CHECK(process.contexts==0&&process.owners==0);
  // Individual owners must already have completed their real cancellation,
  // native retirement and context destruction. JS_ShutDown joins the engine's
  // process-wide helper services; it is never a queue-empty substitute.
  JS_ShutDown();process.phase=ProcessPhase::Disposed;return true;
}
void V8::DisposePlatform(){
  auto& process=Process();std::lock_guard lock(process.mutex);
  CHECK(process.phase==ProcessPhase::Fresh||process.phase==ProcessPhase::Disposed);
  CHECK(process.contexts==0&&process.owners==0);process.platform=nullptr;
  // Keep the resident entropy callback valid for late native destruction.
}
namespace bridge {
bool SourcePhaseImportsEnabled(){return Process().sourcePhaseImports.load(std::memory_order_acquire);}
bool AbortOnUncaughtEnabled(){return Process().abortOnUncaught.load(std::memory_order_acquire);}
bool ExposedGcEnabled(){return Process().exposeGc.load(std::memory_order_acquire);}
bool ImmutableArrayBuffersEnabled() {
  return Process().immutableArrayBuffers.load(std::memory_order_acquire);
}
int32_t InitialStackTraceLimit() {
  return Process().stackTraceLimit.load(std::memory_order_acquire);
}
uint64_t MaxOldSpaceMiB() {
  return Process().maxOldSpaceMiB.load(std::memory_order_acquire);
}
uint64_t MaxSemiSpaceMiB() {
  return Process().maxSemiSpaceMiB.load(std::memory_order_acquire);
}
size_t NativeStackQuotaBytes() {
  const uint64_t kib = Process().stackSizeKiB.load(std::memory_order_acquire);
  return size_t(std::min<uint64_t>(kib, SIZE_MAX >> 10) << 10);
}
void CheckExternalMemoryDelta(int64_t bytes){
  const auto limit=Process().externalMemoryReasonableGiB.load(std::memory_order_acquire);
  const auto maximum=int64_t(limit)*(int64_t(1)<<30);
  CHECK(!limit||(bytes>=-maximum&&bytes<maximum));
}
void RegisterProcessContext(){
  auto& process=Process();std::lock_guard lock(process.mutex);
  CHECK(process.phase==ProcessPhase::Running);CHECK(process.owners!=SIZE_MAX);
  ++process.owners;
}
void RetireProcessContext(){
  auto& process=Process();std::lock_guard lock(process.mutex);
  CHECK(process.phase==ProcessPhase::Running&&process.owners>0);--process.owners;
}
JSContext* NewProcessContext(){
  auto& process=Process();std::lock_guard lock(process.mutex);
  CHECK(process.phase==ProcessPhase::Running);
  CHECK(process.firstContextCreated||process.foreground==std::this_thread::get_id());
  // Serialize first-runtime and self-hosted initialization. Node's worker
  // platform may already exist, but no second JS constructor may race this.
  JSContext* cx=JS_NewContext(UINT32_MAX);if(!cx)return nullptr;
  js::SetEmbeddingInterpreterFrameBudget(cx, kNodeInterpreterFrameBudget);
  InitializeNativeContextMetadata(cx);
  if(!JS::InitSelfHostedCode(cx)){JS_DestroyContext(cx);return nullptr;}
  InitializeNativeDiagnosticFormats(cx);
  JS::ContextOptionsRef(cx).setSharedBufferAllocationRetry(CollectForSharedBuffer);
  // V8 creates a fresh object each time a literal is evaluated, and Node
  // code expects a module-level literal it has dropped to become collectable
  // before the module finishes evaluating (parallel/test-process-finalization).
  // Every compile copies these context options, so module, script, eval and
  // Function code all get the fresh-object bytecode.
  JS::ContextOptionsRef(cx).compileOptions().setSingletonLiterals(false);
  // V8 places a failed property read, a call, a throw and a waiting await at
  // that operation, and stack traces show it. The engine otherwise keeps the
  // position of the operand it evaluated last.
  JS::ContextOptionsRef(cx).compileOptions().setOperationPositions(true);
  // Many of Node's callback wrappers forward arguments through apply, call and
  // Reflect.apply. A nested interpreter for each would use up the native stack
  // long before V8 reports too much recursion.
  JS::ContextOptionsRef(cx).setInlineForwardedCalls(true);
  // V8 starts no script after an execution was terminated until the embedding
  // cancels the termination. The engine otherwise forgets it at once.
  JS::ContextOptionsRef(cx).setUncatchableErrorTerminates(true);
  // The shared ESR engine sweeps its tenured ArrayBuffer backing in the
  // nonincremental collector on the calling thread. Check the configuration
  // on every context so an engine update cannot silently change this mode.
  CHECK(!process.requireSynchronousArrayBufferSweeping || !JS::IsIncrementalGCEnabled(cx));
  process.firstContextCreated=true;CHECK(process.contexts!=SIZE_MAX);++process.contexts;return cx;
}
void DestroyProcessContext(JSContext* cx){
  auto& process=Process();std::lock_guard lock(process.mutex);
  CHECK(process.phase==ProcessPhase::Running&&cx&&process.contexts>0);
  // SpiderMonkey itself checks the creating thread and outstanding rooters.
  JS_DestroyContext(cx);--process.contexts;
}
}
}
