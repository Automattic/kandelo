#ifndef KANDELO_NODE_NATIVE_SOURCE_LOCATION_H
#define KANDELO_NODE_NATIVE_SOURCE_LOCATION_H
#include "js/CharacterEncoding.h"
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
  uint32_t line = source->startLine();
  uint32_t column = source->startColumn().oneOriginValue();
  if (offset != 0) {
    mozilla::Maybe<js::ScriptSource::DataReader> reader;
    bool loaded;
    if (!source->tryLoadSource(cx, reader, &loaded)) return false;
    if (!loaded || offset > (*reader)->length()) return true;
    // Convert only the prefix before the function to UTF-16 coordinates.
    JS::RootedString prefix(cx, (*reader)->substring(cx, 0, offset));
    if (!prefix) return false;
    JS::AutoStableStringChars chars(cx);
    if (!chars.initTwoByte(cx, prefix)) return false;
    AdvanceSourceCoordinates(chars.twoByteChars(), JS_GetStringLength(prefix),
                             &line, &column, uint32_t{1});
  }
  record.enclosingPosition.emplace(MapNativeSourcePosition(&record, line, column));
  return true;
}
}
#endif
