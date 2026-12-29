// CPython fork cases shared by the Node test (host/node/test/python-fork-resume.test.ts)
// and the browser spec (apps/browser-demos/test/python-fork-resume.spec.ts):
// a fork loop with exit statuses, a fork 30 Python frames deep, a fork while
// an exception is being handled, subprocess of a shell and of Python, and a
// pipe from a forked child. The expected output is CPython 3.13's on a Unix
// host.
export const pythonForkScript = [
  "import os, subprocess, sys",
  "def wait(pid):",
  "    return os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1])",
  "matched = 0",
  "for i in range(20):",
  "    pid = os.fork()",
  "    if pid == 0:",
  "        os._exit(i % 7)",
  "    matched += wait(pid) == i % 7",
  "print(\"forks\", matched)",
  "def deep(k):",
  "    if k == 0:",
  "        pid = os.fork()",
  "        if pid == 0:",
  "            os._exit(3)",
  "        return wait(pid)",
  "    return deep(k - 1)",
  "print(\"deep\", deep(30))",
  "try:",
  "    raise ValueError(\"handled\")",
  "except ValueError:",
  "    pid = os.fork()",
  "    if pid == 0:",
  "        os._exit(0 if sys.exc_info()[0] is ValueError else 1)",
  "    print(\"exception\", wait(pid))",
  "pid = os.fork()",
  "if pid == 0:",
  "    os._exit(sum(range(10)))",
  "print(\"child-sum\", wait(pid))",
  "r = subprocess.run([\"/bin/sh\", \"-c\", \"echo sub-$((6 * 7))\"], capture_output=True, text=True)",
  "print(r.stdout.strip(), r.returncode)",
  "r = subprocess.run([sys.executable, \"-c\", \"print('py-child')\"], capture_output=True, text=True)",
  "print(r.stdout.strip(), r.returncode)",
  "read, write = os.pipe()",
  "pid = os.fork()",
  "if pid == 0:",
  "    os.close(read)",
  "    os.write(write, b\"piped\")",
  "    os._exit(0)",
  "os.close(write)",
  "print(os.read(read, 16).decode(), wait(pid))",
].join("\n");

export const pythonForkExpected = [
  "forks 20",
  "deep 3",
  "exception 0",
  "child-sum 45",
  "sub-42 0",
  "py-child 0",
  "piped 0",
].join("\n");
