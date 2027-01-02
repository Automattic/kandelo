module guest_link;

import std.process : spawnProcess, wait;
import std.stdio : stderr;

int main(string[] args)
{
    try
    {
        // The SDK driver links the program and prepares it for fork. This
        // entry point only adds the ABI digest the D archives were built for.
        args[0] = "wasm32-kandelo-cc";
        args ~= "/usr/lib/d/kandelo-abi.o";
        return wait(spawnProcess(args));
    }
    catch (Exception error)
    {
        stderr.writeln("kandelo-d-link: ", error.msg);
        return 1;
    }
}
