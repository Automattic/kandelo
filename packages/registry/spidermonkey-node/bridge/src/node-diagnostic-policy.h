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
inline constexpr Format kScriptImportMeta{
    "Cannot use 'import.meta' outside a module", 0, ErrorKind::Syntax};
// V8 reports a strict assignment to an undeclared name as "<name> is not
// defined", the same text as a read (error-stack.cpp).
inline constexpr char kUndefinedBindingSuffix[] = " is not defined";
// V8's text for a refused redefinition of a non-configurable property is
// "Cannot redefine property: <key>" (error-stack.cpp).
inline constexpr char kRedefineDisallowedPrefix[] = "Cannot redefine property: ";
// V8 refuses a global declaration that conflicts with a non-configurable
// property with one text: a TypeError from eval, a SyntaxError from a script.
inline constexpr Format kEvalRedeclaration{
    "Identifier '{0}' has already been declared", 1, ErrorKind::Type};
inline constexpr Format kScriptRedeclaration{
    "Identifier '{0}' has already been declared", 1, ErrorKind::Syntax};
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

// V8's parser names an unexpected token by its kind, as in
// ParserBase::ReportUnexpectedTokenAt:
// https://github.com/nodejs/node/blob/v26.13.0/deps/v8/src/parsing/parser.cc
enum class UnexpectedToken {
  EndOfInput, Number, String, Identifier, Reserved, StrictReserved,
  Template, EscapedKeyword, RegExp, Other
};
// {0} is the token's source text. A reserved word that is not reserved in
// sloppy mode code reads as an identifier there.
inline const char* UnexpectedTokenMessage(UnexpectedToken token, bool strict) {
  switch (token) {
    case UnexpectedToken::EndOfInput: return "Unexpected end of input";
    case UnexpectedToken::Number: return "Unexpected number";
    case UnexpectedToken::String: return "Unexpected string";
    case UnexpectedToken::Identifier: return "Unexpected identifier '{0}'";
    case UnexpectedToken::Reserved: return "Unexpected reserved word";
    case UnexpectedToken::StrictReserved:
      return strict ? "Unexpected strict mode reserved word"
                    : "Unexpected identifier '{0}'";
    case UnexpectedToken::Template: return "Unexpected template string";
    case UnexpectedToken::EscapedKeyword:
      return "Keyword must not contain escaped characters";
    case UnexpectedToken::RegExp: return "Unexpected regular expression";
    case UnexpectedToken::Other: break;
  }
  return "Unexpected token '{0}'";
}
// {0} is the declared name.
inline constexpr char kRedeclaration[] = "Identifier '{0}' has already been declared";
// Pinned V8 generated keyword lookup's escaped hard and strict token groups:
// an escaped spelling of one of these words is an escaped keyword.
inline constexpr const char* kEscapableReservedWords[] = {
    "break", "case", "catch", "class", "const", "continue", "debugger",
    "default", "delete", "do", "else", "enum", "export", "extends", "false",
    "finally", "for", "function", "if", "implements", "import", "in",
    "instanceof", "interface", "let", "new", "null", "package", "private",
    "protected", "public", "return", "static", "super", "switch", "this",
    "throw", "true", "try", "typeof", "var", "void", "while", "with"};

inline bool IsInvalidRepeatCount(double count) {
  return count < 0 || !std::isfinite(count);
}

}  // namespace kandelo::node::diagnostics

#endif  // KANDELO_NODE_DIAGNOSTIC_POLICY_H
