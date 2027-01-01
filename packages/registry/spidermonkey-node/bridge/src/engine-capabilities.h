#ifndef KANDELO_NODE_ENGINE_CAPABILITIES_H
#define KANDELO_NODE_ENGINE_CAPABILITIES_H

// The Node-facing interface records which optional facilities this adapter supplies.
// Upstream builds without this interface use Node's existing code paths.
#define KANDELO_NODE_ENGINE_OWNS_WRAPPER_TRACING 1
#define KANDELO_NODE_ENGINE_NO_ABSEIL_CONTROL 1
#define KANDELO_NODE_ENGINE_NO_SNAPSHOT_REHASH 1
#define KANDELO_NODE_ENGINE_NO_ISOLATE_STATS_DUMP 1
#define KANDELO_NODE_ENGINE_NO_REPORT_DATA 1
#define KANDELO_NODE_ENGINE_NO_STARTUP_SNAPSHOT 1
#define KANDELO_NODE_ENGINE_NO_EXTERNAL_SHARED_MEMORY 1

namespace kandelo::node::engine {
// Node's C++ interface needs a compile-time bound in UTF-16 code units.
// The selected adapter checks this value against its engine during the build.
inline constexpr int kMaxStringLength = (1 << 30) - 2;
}  // namespace kandelo::node::engine

#endif
