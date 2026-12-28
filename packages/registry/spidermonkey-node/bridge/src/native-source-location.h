#ifndef KANDELO_NODE_NATIVE_SOURCE_LOCATION_H
#define KANDELO_NODE_NATIVE_SOURCE_LOCATION_H
#include "js/CharacterEncoding.h"
#include "util/Unicode.h"
#include "vm/JSScript.h"
namespace kandelo::node {
// Advance a position over source text, counting lines as JavaScript does.
template <typename Number>
inline void AdvanceSourceCoordinates(const char16_t* units, size_t length,
                                     Number* line, Number* column, Number firstColumn) {
  for (size_t index = 0; index < length; ++index) {
    const char16_t unit = units[index];
    if (unit == '\r' || unit == '\n' || unit == 0x2028 || unit == 0x2029) {
      if (unit == '\r' && index + 1 < length && units[index + 1] == '\n') ++index;
      ++*line;
      *column = firstColumn;
    } else {
      ++*column;
    }
  }
}

inline bool IsSourceLineTerminator(char16_t unit) {
  return unit == '\r' || unit == '\n' || unit == 0x2028 || unit == 0x2029;
}

// Where code ends on the line [start, end): at a `//` comment, or at the end.
// Strings, templates and block comments are skipped; a regular expression
// literal that contains a quote or `//` before the comment can mislead it.
inline size_t SourceLineCodeEnd(const char16_t* units, size_t start, size_t end) {
  for (size_t index = start; index < end;) {
    const char16_t unit = units[index];
    if (unit == '\'' || unit == '"' || unit == '`') {
      for (++index; index < end && units[index] != unit; ++index) {
        if (units[index] == '\\') ++index;
      }
      ++index;
    } else if (unit == '/' && index + 1 < end && units[index + 1] == '/') {
      return index;
    } else if (unit == '/' && index + 1 < end && units[index + 1] == '*') {
      index += 2;
      while (index + 1 < end && !(units[index] == '*' && units[index + 1] == '/')) ++index;
      index += 2;
    } else {
      ++index;
    }
  }
  return end;
}

// WHY C++: this reads SpiderMonkey's C++ ScriptSource text inside the
// bridge, which embeds the engine through its C++ API.
//
// The start of an explicit class constructor's member name. V8 reports a
// class constructor at this member, while SpiderMonkey's extent starts at the
// class because toString returns the whole class. Only whitespace and
// comments separate the name, `constructor` or a quoted 'constructor', from
// the parameter list at `parameters`. `units` is the source text before
// `parameters`; the member lies after `classStart`. Returns Nothing when the
// text does not end in such a name.
inline mozilla::Maybe<size_t> FindConstructorMemberStart(
    const char16_t* units, size_t classStart, size_t parameters) {
  size_t index = parameters;
  while (index > classStart) {
    const char16_t unit = units[index - 1];
    if (IsSourceLineTerminator(unit)) {
      // The line before may end in a `//` comment.
      size_t lineEnd = index - 1;
      if (unit == '\n' && lineEnd > classStart && units[lineEnd - 1] == '\r') --lineEnd;
      size_t lineStart = lineEnd;
      while (lineStart > classStart && !IsSourceLineTerminator(units[lineStart - 1])) --lineStart;
      index = SourceLineCodeEnd(units, lineStart, lineEnd);
    } else if (js::unicode::IsSpace(unit)) {
      --index;
    } else if (unit == '/' && index - classStart >= 4 && units[index - 2] == '*') {
      size_t open = index - 2;
      while (open > classStart + 1 && !(units[open - 2] == '/' && units[open - 1] == '*')) --open;
      if (open <= classStart + 1) return mozilla::Nothing();
      index = open - 2;
    } else {
      break;
    }
  }
  if (index == classStart) return mozilla::Nothing();
  const char16_t last = units[index - 1];
  if (last == '\'' || last == '"') {
    for (size_t open = index - 1; open > classStart; --open) {
      if (units[open - 1] != last) continue;
      size_t escapes = 0;
      while (open - 1 - escapes > classStart && units[open - 2 - escapes] == '\\') ++escapes;
      if (escapes % 2 == 0) return mozilla::Some(open - 1);
    }
    return mozilla::Nothing();
  }
  static constexpr char16_t kName[] = u"constructor";
  constexpr size_t kLength = sizeof(kName) / sizeof(kName[0]) - 1;
  if (index - classStart < kLength) return mozilla::Nothing();
  const size_t start = index - kLength;
  for (size_t offset = 0; offset < kLength; ++offset) {
    if (units[start + offset] != kName[offset]) return mozilla::Nothing();
  }
  return mozilla::Some(start);
}

// SpiderMonkey positions are unsigned and bounded, while V8 accepts any
// signed 32-bit line and column offset. The bridge compiles at an in-range
// physical origin and maps each engine position through the caller's origin.
// Lines before the physical start belong to no compiled source, so they stay
// as they are. A function body begins on the line after its generated
// header, and the column offset applies only to the first caller line.
inline v8::NativeSourcePosition MapNativeSourcePosition(
    uint32_t line, uint32_t column, uint32_t physicalLine, uint32_t physicalColumn,
    v8::NativeSourceOrigin origin) {
  if (line < physicalLine) return {line, column};
  int64_t relativeLine = int64_t(line) - physicalLine;
  int64_t relativeColumn = column;
  if (relativeLine == 0) {
    relativeColumn -= int64_t(physicalColumn) - 1;
  } else if (origin.functionBody) {
    --relativeLine;
  }
  if (relativeLine == 0) relativeColumn += origin.columnOffset;
  return {origin.lineOffset + relativeLine + 1, relativeColumn};
}

inline v8::NativeSourcePosition MapNativeSourcePosition(
    const v8::NativeSourceRecord* record, uint32_t line, uint32_t column) {
  if (!record) return {line, column};
  const auto* source = record->source.get();
  return MapNativeSourcePosition(line, column, source->startLine(),
                                 source->startColumn().oneOriginValue(), record->origin);
}

// V8 computes positions in 32-bit signed arithmetic, so an offset near either
// limit wraps. Keep the arithmetic wide and wrap only at the API boundary.
inline int32_t NativeSourceApiCoordinate(int64_t coordinate) {
  return static_cast<int32_t>(coordinate);
}

// The caller-visible start of the record's function. A source whose text
// the engine no longer holds leaves the position unknown.
inline bool ReadNativeEnclosingPosition(JSContext* cx, v8::NativeSourceRecord& record) {
  if (record.enclosingPosition) return true;
  auto* source = record.source.get();
  const auto offset = record.key.second;
  // An explicit constructor's member lies before its parameter list.
  const auto end = record.constructorParameters.valueOr(offset);
  uint32_t line = source->startLine();
  uint32_t column = source->startColumn().oneOriginValue();
  if (end != 0) {
    mozilla::Maybe<js::ScriptSource::DataReader> reader;
    bool loaded;
    if (!source->tryLoadSource(cx, reader, &loaded)) return false;
    if (!loaded || end > (*reader)->length()) return true;
    // Count UTF-16 coordinates over text read as strings; source offsets
    // may count UTF-8 units.
    auto advance = [&](uint32_t from, uint32_t to, bool member) {
      JS::RootedString text(cx, (*reader)->substring(cx, from, to));
      if (!text) return false;
      JS::AutoStableStringChars chars(cx);
      if (!chars.initTwoByte(cx, text)) return false;
      size_t length = JS_GetStringLength(text);
      if (member) {
        // A member the text does not show leaves the class start, as for a
        // synthesized constructor.
        length = FindConstructorMemberStart(chars.twoByteChars(), 0, length).valueOr(0);
      }
      AdvanceSourceCoordinates(chars.twoByteChars(), length, &line, &column, uint32_t{1});
      return true;
    };
    if (offset != 0 && !advance(0, offset, false)) return false;
    if (record.constructorParameters && !advance(offset, end, true)) return false;
  }
  record.enclosingPosition.emplace(MapNativeSourcePosition(&record, line, column));
  return true;
}
}
#endif
