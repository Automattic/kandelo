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
// V8 reports an await expression outside an async function or module body
// where it expects the statement to end, and one in an async function's
// parameters by its own rule (ParserBase::ExpectSemicolon and
// ParseAwaitExpression).
inline constexpr Format kAwaitNotInAsyncContext{
    "await is only valid in async functions and the top level bodies of modules",
    0, ErrorKind::Syntax};
inline constexpr Format kAwaitExpressionFormalParameter{
    "Illegal await-expression in formal parameters of async function", 0,
    ErrorKind::Syntax};
inline constexpr Format kScriptImport{
    "Cannot use import statement outside a module", 0, ErrorKind::Syntax};
inline constexpr Format kScriptImportMeta{
    "Cannot use 'import.meta' outside a module", 0, ErrorKind::Syntax};
// V8 reports a strict assignment to an undeclared name as "<name> is not
// defined", the same text as a read (error-stack.cpp).
inline constexpr char kUndefinedBindingSuffix[] = " is not defined";
// V8's texts for object-model refusals that SpiderMonkey words differently
// (error-stack.cpp maps engine error numbers to them). {0} is the property
// key as V8 prints keys. V8 prints the doubled spaces in the two
// "adding property" texts.
inline constexpr char kRedefineDisallowed[] = "Cannot redefine property: {0}";
// V8 reports a property read or write on undefined or null by the operation:
// {0} is the key as V8 prints keys, {1} is "undefined" or "null".
inline constexpr char kNullishPropertyRead[] = "Cannot read properties of {1} (reading '{0}')";
inline constexpr char kNullishPropertyWrite[] = "Cannot set properties of {1} (setting '{0}')";
// V8 refuses a new property on a non-extensible object by the operation: an
// assignment adds it, a class field defines it. {0} is the key.
inline constexpr char kAddPropertyNonExtensible[] = "Cannot add property {0}, object is not extensible";
inline constexpr char kDefinePropertyNonExtensible[] =
    "Cannot define property {0}, object is not extensible";
// V8's texts that several engine errors share.
inline constexpr char kNullishToObject[] = "Cannot convert undefined or null to object";
inline constexpr char kObjectToPrimitive[] = "Cannot convert object to primitive value";
inline constexpr char kInvalidWeakMapKey[] = "Invalid value used as weak map key";
inline constexpr char kInvalidWeakSetValue[] = "Invalid value used in weak set";
// V8 names the class called without new. {0} is its name.
inline constexpr Format kClassConstructorCall{
    "Class constructor {0} cannot be invoked without 'new'", 1, ErrorKind::Type};
inline constexpr char kAnonymousClassConstructorCall[] = "Class constructors cannot be invoked without 'new'";
// V8 names all the flags given to RegExp, not the one it refuses. {0} is their
// text.
inline constexpr Format kInvalidRegExpFlags{
    "Invalid flags supplied to RegExp constructor '{0}'", 1, ErrorKind::Syntax};
// V8's text for a BigInt past its size limit, a RangeError.
inline constexpr char kBigIntTooBig[] = "Maximum BigInt size exceeded";
inline constexpr char kProxyDefinePropertyNonConfigurable[] =
    "'defineProperty' on proxy: trap returned truish for defining non-configurable "
    "property '{0}' which is either non-existent or configurable in the proxy target";
inline constexpr char kProxyDefinePropertyNonConfigurableWritable[] =
    "'defineProperty' on proxy: trap returned truish for defining non-configurable "
    "property '{0}' which cannot be non-writable, unless there exists a corresponding "
    "non-configurable, non-writable own property of the target object.";
inline constexpr char kProxyDefinePropertyNonExtensible[] =
    "'defineProperty' on proxy: trap returned truish for adding property '{0}'  "
    "to the non-extensible proxy target";
inline constexpr char kProxyDefinePropertyIncompatible[] =
    "'defineProperty' on proxy: trap returned truish for adding property '{0}'  "
    "that is incompatible with the existing property in the proxy target";
inline constexpr char kProxyDefinePropertyFalsish[] =
    "'defineProperty' on proxy: trap returned falsish for property '{0}'";
inline constexpr char kProxyDeletePropertyNonExtensible[] =
    "'deleteProperty' on proxy: trap returned truish for property '{0}' but the "
    "proxy target is non-extensible";
inline constexpr char kProxyDeletePropertyFalsish[] =
    "'deleteProperty' on proxy: trap returned falsish for property '{0}'";
inline constexpr char kProxyGetOwnPropertyDescriptorIncompatible[] =
    "'getOwnPropertyDescriptor' on proxy: trap returned descriptor for property '{0}' "
    "that is incompatible with the existing property in the proxy target";
inline constexpr char kProxyGetOwnPropertyDescriptorInvalid[] =
    "'getOwnPropertyDescriptor' on proxy: trap returned neither object nor "
    "undefined for property '{0}'";
inline constexpr char kProxyGetOwnPropertyDescriptorNonConfigurable[] =
    "'getOwnPropertyDescriptor' on proxy: trap reported non-configurability for "
    "property '{0}' which is either non-existent or configurable in the proxy target";
inline constexpr char kProxyGetOwnPropertyDescriptorNonConfigurableWritable[] =
    "'getOwnPropertyDescriptor' on proxy: trap reported non-configurable and "
    "non-writable for property '{0}' which is non-configurable, writable in the "
    "proxy target";
inline constexpr char kProxyGetPrototypeOfInvalid[] =
    "'getPrototypeOf' on proxy: trap returned neither object nor null";
inline constexpr char kProxyGetPrototypeOfNonExtensible[] =
    "'getPrototypeOf' on proxy: proxy target is non-extensible but the trap did "
    "not return its actual prototype";
inline constexpr char kProxyOwnKeysMissing[] =
    "'ownKeys' on proxy: trap result did not include '{0}'";
inline constexpr char kProxyOwnKeysNonExtensible[] =
    "'ownKeys' on proxy: trap returned extra keys but proxy target is non-extensible";
inline constexpr char kProxyOwnKeysDuplicateEntries[] =
    "'ownKeys' on proxy: trap returned duplicate entries";
inline constexpr char kProxyPreventExtensionsExtensible[] =
    "'preventExtensions' on proxy: trap returned truish but the proxy target is "
    "extensible";
inline constexpr char kProxyPreventExtensionsFalsish[] =
    "'preventExtensions' on proxy: trap returned falsish";
inline constexpr char kProxySetFrozenData[] =
    "'set' on proxy: trap returned truish for property '{0}' which exists in the "
    "proxy target as a non-configurable and non-writable data property with a "
    "different value";
inline constexpr char kProxySetFrozenAccessor[] =
    "'set' on proxy: trap returned truish for property '{0}' which exists in the "
    "proxy target as a non-configurable and non-writable accessor property without "
    "a setter";
inline constexpr char kProxySetFalsish[] =
    "'set' on proxy: trap returned falsish for property '{0}'";
inline constexpr char kProxySetPrototypeOfNonExtensible[] =
    "'setPrototypeOf' on proxy: trap returned truish for setting a new prototype "
    "on the non-extensible proxy target";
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
inline constexpr Format kArrayBufferAllocationFailed{
    "Array buffer allocation failed", 0, ErrorKind::Range};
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
// V8's scanner words the source it cannot read as a token, as in
// Scanner::ScanSingleToken and ParserBase::ReportUnexpectedTokenAt: most
// such source is an invalid or unexpected token, and some has its own text.
// https://github.com/nodejs/node/blob/v26.13.0/deps/v8/src/common/message-template.h
inline constexpr char kInvalidOrUnexpectedToken[] = "Invalid or unexpected token";
inline constexpr char kUnterminatedRegExp[] = "Invalid regular expression: missing /";
inline constexpr char kMalformedRegExpFlags[] = "Invalid regular expression flags";
inline constexpr char kUnterminatedTemplateExpr[] = "Missing } in template expression";
inline constexpr char kInvalidHexEscapeSequence[] = "Invalid hexadecimal escape sequence";
inline constexpr char kInvalidUnicodeEscapeSequence[] = "Invalid Unicode escape sequence";
inline constexpr char kUndefinedUnicodeCodePoint[] = "Undefined Unicode code-point";
inline constexpr char kTrailingNumericSeparator[] =
    "Numeric separators are not allowed at the end of numeric literals";
inline constexpr char kContinuousNumericSeparator[] =
    "Only one underscore is allowed as numeric separator";
// V8's words for its parser's other refusals. {0} is the name or word that the
// engine's message carries.
inline constexpr char kIllegalReturn[] = "Illegal return statement";
inline constexpr char kIllegalBreak[] = "Illegal break statement";
inline constexpr char kNoIterationStatement[] =
    "Illegal continue statement: no surrounding iteration statement";
inline constexpr char kNewlineAfterThrow[] = "Illegal newline after throw";
inline constexpr char kNoCatchOrFinally[] = "Missing catch or finally after try";
inline constexpr char kMultipleDefaultsInSwitch[] =
    "More than one default clause in switch statement";
inline constexpr char kMissingFunctionName[] = "Function statements require a function name";
inline constexpr char kInvalidLhsInAssignment[] = "Invalid left-hand side in assignment";
inline constexpr char kInvalidLhsInFor[] = "Invalid left-hand side in for-loop";
inline constexpr char kInvalidLhsInPrefixOp[] =
    "Invalid left-hand side expression in prefix operation";
inline constexpr char kInvalidLhsInPostfixOp[] =
    "Invalid left-hand side expression in postfix operation";
inline constexpr char kInvalidDestructuringTarget[] = "Invalid destructuring assignment target";
inline constexpr char kForOfLoopInitializer[] =
    "for-of loop variable declaration may not have an initializer.";
inline constexpr char kLetInLexicalBinding[] = "let is disallowed as a lexically bound name";
inline constexpr char kUnexpectedLexicalDeclaration[] =
    "Lexical declaration cannot appear in a single-statement context";
inline constexpr char kGeneratorInSingleStatementContext[] =
    "Generators can only be declared at the top level or inside a block.";
inline constexpr char kAsyncFunctionInSingleStatementContext[] =
    "Async functions can only be declared at the top level or inside a block.";
inline constexpr char kParamDupe[] = "Duplicate parameter name not allowed in this context";
inline constexpr char kParamAfterRest[] = "Rest parameter must be last formal parameter";
inline constexpr char kElementAfterRest[] = "Rest element must be last element";
inline constexpr char kBadGetterArity[] = "Getter must not have any formal parameters.";
inline constexpr char kBadSetterArity[] = "Setter must have exactly one formal parameter.";
inline constexpr char kDuplicateProto[] =
    "Duplicate __proto__ fields are not allowed in object literals";
inline constexpr char kDuplicateConstructor[] = "A class may only have one constructor";
inline constexpr char kInvalidPrivateFieldResolution[] =
    "Private field '{0}' must be declared in an enclosing class";
inline constexpr char kUnexpectedSuper[] = "'super' keyword unexpected here";
inline constexpr char kUnexpectedNewTarget[] = "new.target expression is not allowed here";
inline constexpr char kYieldInParameter[] = "Yield expression not allowed in formal parameter";
inline constexpr char kStrictFunction[] =
    "In strict mode code, functions can only be declared at top level or inside a block.";
inline constexpr char kSloppyFunction[] =
    "In non-strict mode code, functions can only be declared at top level, inside a block, "
    "or as the body of an if statement.";
inline constexpr char kIllegalUseStrict[] =
    "Illegal 'use strict' directive in function with non-simple parameter list";
inline constexpr char kStrictWith[] = "Strict mode code may not include a with statement";
inline constexpr char kStrictDelete[] = "Delete of an unqualified identifier in strict mode.";
inline constexpr char kStrictOctalLiteral[] = "Octal literals are not allowed in strict mode.";
inline constexpr char kStrictDecimalWithLeadingZero[] =
    "Decimals with leading zeros are not allowed in strict mode.";
inline constexpr char kStrictOctalEscape[] =
    "Octal escape sequences are not allowed in strict mode.";
inline constexpr char kStrict8Or9Escape[] = "\\8 and \\9 are not allowed in strict mode.";
inline constexpr char kTemplateOctalLiteral[] =
    "Octal escape sequences are not allowed in template strings.";
inline constexpr char kTemplate8Or9Escape[] =
    "\\8 and \\9 are not allowed in template strings.";
inline constexpr char kStrictEvalArguments[] = "Unexpected eval or arguments in strict mode";
inline constexpr char kOptionalChainingNoNew[] = "Invalid optional chain from new expression";
inline constexpr char kOptionalChainingNoTemplate[] = "Invalid tagged template on optional chain";
inline constexpr char kUnexpectedTokenUnaryExponentiation[] =
    "Unary operator used immediately before exponentiation expression. "
    "Parenthesis must be used to disambiguate operator precedence";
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
