#ifndef KANDELO_ENGINE_PROCESS_H
#define KANDELO_ENGINE_PROCESS_H
#include <cstdint>
#include <string>
#include <string_view>
struct JSContext;
namespace v8::bridge {
void RegisterProcessContext();
void RegisterNativeBufferOwnerFactory();
void InitializeNativeContextMetadata(JSContext*);
void RetireProcessContext();
bool ExposedGcEnabled();
JSContext* NewProcessContext();
void DestroyProcessContext(JSContext*);

// V8's --no-concurrent-array-buffer-sweeping asks gc() to free collected
// backing stores before it returns. This engine's testing gc is already a
// synchronous full collection. The positive flag is not recognized.
inline bool IsDisabledConcurrentArrayBufferSweeping(std::string_view raw) {
  std::string normalized(raw);
  if (normalized.find('=') != std::string::npos) return false;
  for (char& character : normalized) {
    if (character == '_') character = '-';
  }
  return normalized == "--no-concurrent-array-buffer-sweeping";
}
}
#endif
