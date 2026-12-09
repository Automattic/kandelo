#if !os(Kandelo)
#error("Expected Swift to identify Kandelo as the operating system")
#endif

#if !arch(wasm32)
#error("Expected Kandelo's wasm32 Swift target")
#endif
