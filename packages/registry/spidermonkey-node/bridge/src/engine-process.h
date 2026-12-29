#ifndef KANDELO_ENGINE_PROCESS_H
#define KANDELO_ENGINE_PROCESS_H
#include <cstddef>
#include <cstdint>
struct JSContext;
namespace v8::bridge {
void RegisterProcessContext();
void RegisterNativeBufferOwnerFactory();
void InitializeNativeContextMetadata(JSContext*);
void InitializeNativeDiagnosticFormats(JSContext*);
// Collects before the engine reports that a large buffer does not fit.
void CollectForLargeAllocation();
// Gives a large shared buffer the second try that the engine gives only an
// ArrayBuffer. Returns whether the engine should try the allocation again.
bool CollectForSharedBuffer(JSContext*,size_t bytes);
void RetireProcessContext();
bool ExposedGcEnabled();
bool ImmutableArrayBuffersEnabled();
int32_t InitialStackTraceLimit();
// --max-old-space-size in MiB, or zero when the option was not given.
uint64_t MaxOldSpaceMiB();
// --max-semi-space-size in MiB, or zero when the option was not given.
uint64_t MaxSemiSpaceMiB();
// --stack-size (984 KiB unless given) in bytes, for isolates whose
// constraints set no stack limit.
size_t NativeStackQuotaBytes();
JSContext* NewProcessContext();
void DestroyProcessContext(JSContext*);
}
#endif
