interface Computer {
  spawn(path: string, args: string[], options: { pty: boolean }): Promise<{ pid: number; exit: Promise<number> }>;
  onPtyOutput(pid: number, listener: (data: Uint8Array) => void): void;
  ptyWrite(pid: number, data: Uint8Array): void;
  signalProcess(pid: number, signal: number): Promise<boolean>;
}

/** Programs that fill a terminal before anybody listens to it. WHY not in the
 * tests: Node.js and the browsers run the same. */
export async function unheardTerminals(computer: Computer) {
  const start = (what: string) => computer.spawn("/bin/terminal-output", ["terminal-output", what], { pty: true });
  const hear = (pid: number) => {
    const decoder = new TextDecoder();
    const heard = {
      text: "",
      look: () => {},
      until: (enough: () => boolean) => new Promise<void>((resolve) => {
        heard.look = () => { if (enough()) resolve(); };
        heard.look();
      }),
    };
    computer.onPtyOutput(pid, (data) => { heard.text += decoder.decode(data); heard.look(); });
    return heard;
  };
  const watcher = hear((await start("watch")).pid);
  let filled = 0;
  const fill = async () => {
    const program = await start("write");
    filled += 1;
    await watcher.until(() => watcher.text.split("full").length > filled);
    return program;
  };

  const late = await fill();
  const lateOutput = hear(late.pid);
  const lateStatus = await late.exit;

  const interrupted = await fill();
  computer.ptyWrite(interrupted.pid, new Uint8Array([3]));
  const interruptedStatus = await interrupted.exit;
  const keptOutput = hear(interrupted.pid);
  await keptOutput.until(() => keptOutput.text.includes("^C"));

  const killed = await fill();
  await computer.signalProcess(killed.pid, 9);
  const killedStatus = await killed.exit;

  // The computer ends while this one waits.
  await fill();
  return {
    late: { status: lateStatus, output: lateOutput.text },
    interrupted: { status: interruptedStatus, output: keptOutput.text },
    killed: killedStatus,
  };
}

export const everyLine = (): string =>
  Array.from({ length: 30_000 }, (_, line) => `line ${String(line).padStart(5, "0")}\r\n`).join("");
