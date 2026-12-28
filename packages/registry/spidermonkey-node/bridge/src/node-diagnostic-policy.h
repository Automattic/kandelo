#ifndef KANDELO_NODE_DIAGNOSTIC_POLICY_H
#define KANDELO_NODE_DIAGNOSTIC_POLICY_H

#include <cmath>
#include <cstdint>

namespace kandelo::node::diagnostics {

enum class ErrorKind { Syntax, Type, Range, Reference };

struct Format {
  const char* message;
  uint16_t argumentCount;
  ErrorKind kind;
};

// Arguments are already converted to strings by the runtime. Numbered fields
// refer to those arguments, with {0} referring to the first.
inline constexpr Format kMissingConstInitializer{
    "Missing initializer in const declaration", 0, ErrorKind::Syntax};
inline constexpr Format kMissingDestructuringInitializer{
    "Missing initializer in destructuring declaration", 0, ErrorKind::Syntax};
inline constexpr Format kScriptImport{
    "Cannot use import statement outside a module", 0, ErrorKind::Syntax};
// V8 reports a strict assignment to an undeclared name as "<name> is not
// defined", the same text as a read (error-stack.cpp).
inline constexpr char kUndefinedBindingSuffix[] = " is not defined";
inline constexpr Format kSymbolToString{
    "Cannot convert a Symbol value to a string", 0, ErrorKind::Type};
inline constexpr Format kTypedArrayLength{
    "Invalid typed array length: {0}", 1, ErrorKind::Range};
inline constexpr Format kInvalidRepeatCount{
    "Invalid count value: {0}", 1, ErrorKind::Range};
inline constexpr Format kInvalidStringLength{
    "Invalid string length", 0, ErrorKind::Range};
// {1} is the object that owns the accessor, formatted as V8 formats objects
// in messages: "#<Constructor>", "[object Tag]" or an error's own summary.
inline constexpr Format kGetterOnly{
    "Cannot set property {0} of {1} which has only a getter", 2,
    ErrorKind::Type};
// {1} is the object the delete targeted, formatted as for kGetterOnly.
inline constexpr Format kCantDelete{
    "Cannot delete property '{0}' of {1}", 2, ErrorKind::Type};
// {1} is the receiver's typeof ("object" or "function"); {2} is the
// receiver, formatted as for kGetterOnly.
inline constexpr Format kStrictReadOnlyProperty{
    "Cannot assign to read only property '{0}' of {1} '{2}'", 3,
    ErrorKind::Type};
inline constexpr Format kInvalidArrayBufferLength{
    "Invalid array buffer length", 0, ErrorKind::Range};
inline constexpr Format kInvalidArrayBufferMaxLength{
    "Invalid array buffer max length", 0, ErrorKind::Range};

// V8 reports a synthetic module export that the module did not declare as
// a ReferenceError (SyntheticModule::SetExport), and Node passes it on.
inline constexpr Format kSyntheticExportUndefined{
    "Export '{0}' is not defined in module", 1, ErrorKind::Reference};

inline bool IsInvalidRepeatCount(double count) {
  return count < 0 || !std::isfinite(count);
}

}  // namespace kandelo::node::diagnostics

#endif  // KANDELO_NODE_DIAGNOSTIC_POLICY_H
