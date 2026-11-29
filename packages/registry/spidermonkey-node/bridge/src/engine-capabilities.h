#ifndef KANDELO_NODE_ENGINE_CAPABILITIES_H
#define KANDELO_NODE_ENGINE_CAPABILITIES_H

namespace kandelo::node::engine {
// Node's C++ interface needs a compile-time bound in UTF-16 code units.
// The selected adapter checks this value against its engine during the build.
inline constexpr int kMaxStringLength = (1 << 30) - 2;
}  // namespace kandelo::node::engine

#endif
