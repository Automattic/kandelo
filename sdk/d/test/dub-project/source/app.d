import std.file : thisExePath;
import std.process : execute;
import std.stdio : write, writeln;
import answer : numberFromDependency;

void main(string[] args)
{
    if (args.length > 1)
    {
        write("child process ran");
        return;
    }
    // Starting a process makes this program fork-capable, so it runs only if
    // the guest's link prepared it for fork exactly once.
    const child = execute([thisExePath(), "child"]);
    assert(child.status == 0 && child.output == "child process ran", child.output);
    writeln("DUB guest result ", numberFromDependency(42));
}
