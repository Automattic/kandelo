// LDC checks that a call to a function with debug info, defined in the same
// module, has a source location. The compiler adds a call to this function to
// each loop, and DRuntime's own debug build compiles both together.
module debug_info;

extern(C) void __ldc_kandelo_gc_safepoint() nothrow @nogc
{
}

extern(C) int sum(const(int)* values, int count)
{
    int total;
    foreach (i; 0 .. count)
    {
        scope (exit)
            total += values[i];
        if (values[i] == 3)
            continue;
        total ^= i;
    }
    while (*values)
    {
    }
    return total;
}
