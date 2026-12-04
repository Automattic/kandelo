import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { KmsBitmapRelay } from '../src/dri/kms-bitmap-relay';
import { startKmsBitmapDisplay } from '../src/dri/kms-bitmap-display-bootstrap';
import { attachKmsBitmapDisplay } from '../src/dri/kms-bitmap-display';
import { confirmLossAfterCaptureError } from '../src/dri/kms-bitmap-recovery';
import { createCentralizedKernelWorkerTestDouble } from '../src/kernel-worker';
function deferred<T>() {
    let resolve!: (value: T) => void;
    let reject!: (error: unknown) => void;
    const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
    return { promise, resolve, reject };
}
function setup(
    useDefaultCapture = false,
    ready = true,
    capture: (source: OffscreenCanvas) => ImageBitmap | null | Promise<ImageBitmap | null> = source => createImageBitmap(source),
) {
    const packets: any[] = [];
    const waiters: ((value: any) => void)[] = [];
    const port = { onmessage: null as ((event: any) => void) | null, onmessageerror: null as (() => void) | null,
        start: vi.fn(), close: vi.fn(), postMessage: vi.fn((packet: any, _transfer?: any) => {
            if (waiters.length)
                waiters.shift()!(packet);
            else
                packets.push(packet);
        }) };
    const error = deferred<Error>();
    const fail = vi.fn((value: Error) => error.resolve(value));
    const relay = useDefaultCapture
        ? new KmsBitmapRelay(port as unknown as MessagePort, fail)
        : new KmsBitmapRelay(port as unknown as MessagePort, fail, capture);
    relay.changed(0);
    relay.changed(1);
    const canvas = { width: 3072, height: 1728 } as OffscreenCanvas;
    const cursor = { width: 3072, height: 1728 } as OffscreenCanvas;
    const receive = (value: any) => port.onmessage?.({ data: value });
    if (ready) receive({ type: 'ready' });
    const next = () => packets.length ? Promise.resolve(packets.shift()) : new Promise<any>(resolve => waiters.push(resolve));
    async function close() {
        const done = relay.close();
        const packet = await next();
        expect(packet.type).toBe('retire');
        receive({ type: 'retired', sequence: packet.sequence });
        await done;
    }
    cleanups.push(() => relay.close().catch(() => { }));
    return { relay, port, canvas, cursor, fail, error, next, receive, close, ack: (sequence: number) => receive({ type: 'ack', sequence }) };
}
let cleanups: (() => Promise<void>)[] = [];
function bitmap() { return { width: 3072, height: 1728, close: vi.fn() } as unknown as ImageBitmap; }
beforeEach(() => vi.useFakeTimers());
afterEach(async () => { const done = cleanups.map(close => close()); await vi.runAllTimersAsync(); await Promise.all(done); cleanups = []; vi.unstubAllGlobals(); vi.useRealTimers(); });
describe('bounded KMS bitmap device ownership and retirement', () => {
    it('retains dirty planes without native capture until the display is ready', async () => {
        const s = setup(false, false);
        const create = vi.fn().mockResolvedValue(bitmap());
        vi.stubGlobal('createImageBitmap', create);
        s.relay.present(s.canvas, s.cursor);
        s.relay.changed(0);
        expect(create).not.toHaveBeenCalled();
        expect(s.port.postMessage).not.toHaveBeenCalled();
        s.receive({ type: 'ready' });
        s.relay.present(s.canvas, s.cursor);
        expect((await s.next()).planes).toEqual([0, 1]);
        s.ack(1);
        await s.close();
    });
    it('retries a deferred plane without skipping a sequence or leaking its sibling', async () => {
        const discardedCursor = bitmap();
        const readyFrames = [bitmap(), bitmap()];
        const capture = vi.fn()
            .mockReturnValueOnce(null)
            .mockResolvedValueOnce(discardedCursor)
            .mockResolvedValueOnce(readyFrames[0])
            .mockResolvedValueOnce(readyFrames[1]);
        const s = setup(false, true, capture);
        s.relay.present(s.canvas, s.cursor);
        await vi.advanceTimersByTimeAsync(0);
        expect(discardedCursor.close).toHaveBeenCalledOnce();
        expect(s.port.postMessage).not.toHaveBeenCalled();
        expect(s.fail).not.toHaveBeenCalled();

        s.relay.present(s.canvas, s.cursor);
        expect(await s.next()).toEqual({ type: 'frame', sequence: 1, planes: [0, 1], frames: readyFrames });
        s.ack(1);
        await s.close();
    });
    it('fences a display closed before initialization without capturing it', async () => {
        const s = setup(false, false);
        const create = vi.fn(); vi.stubGlobal('createImageBitmap', create);
        const done = s.relay.close();
        const retire = await s.next();
        expect(retire).toEqual({type: 'retire', sequence: 0});
        s.receive({type: 'ready'});
        s.relay.present(s.canvas);
        expect(create).not.toHaveBeenCalled();
        s.receive({type: 'retired', sequence: 0});
        await done;
        expect(s.fail).not.toHaveBeenCalled();
    });
    it('reports a missing initialization receipt and retains retirement failure', async () => {
        const s = setup(false, false);
        await vi.advanceTimersByTimeAsync(3000);
        expect(await s.error.promise).toBeInstanceOf(Error);
        const rejected = expect(s.relay.close()).rejects.toThrow('did not become ready');
        expect(await s.next()).toEqual({type: 'retire', sequence: 0});
        s.receive({type: 'ready'});
        s.receive({type: 'retired', sequence: 0});
        await rejected;
    });
    it('refuses duplicate initialization without publishing any frame', async () => {
        const s = setup();
        s.receive({type: 'ready'});
        const rejected = expect(s.relay.close()).rejects.toThrow('acknowledgement');
        expect(await s.next()).toEqual({type: 'retire', sequence: 0});
        s.receive({type: 'retired', sequence: 0});
        await rejected;
    });
    it('retains producer pixels when an unchanged frame is presented again', async () => {
        const s = setup(true);
        const source = Object.assign(s.canvas, { pixels: [36, 36, 36], transferToImageBitmap: () => {
            const image = Object.assign(bitmap(), { pixels: [...source.pixels] });
            source.pixels.fill(0);
            return image;
        } });
        vi.stubGlobal('createImageBitmap', vi.fn(() => Object.assign(bitmap(), { pixels: [...source.pixels] })));
        s.relay.present(source);
        const first = await s.next();
        expect(first.frames[0].pixels).toEqual([36, 36, 36]);
        s.ack(first.sequence);
        // A swap/commit can present a cached frame without redrawing the
        // retained producer canvas. Device capture must preserve those pixels.
        s.relay.changed(0);
        s.relay.present(source);
        const second = await s.next();
        expect(second.frames[0].pixels).toEqual([36, 36, 36]);
        expect(source.pixels).toEqual([36, 36, 36]);
        s.ack(second.sequence);
        await s.close();
    });

    it('starts fatal retirement after entry unwind and retains its failed fence for destroy', async () => {
        const pending = deferred<void>();
        const observed = deferred<void>();
        const close = vi.fn(() => pending.promise);
        const fatal = vi.fn(() => { expect(close).toHaveBeenCalledOnce(); observed.resolve(); });
        const diagnostic = vi.fn();
        const worker = createCentralizedKernelWorkerTestDouble({ callbacks: {
            onKernelFatal: fatal, onHostDiagnostic: diagnostic,
        } });
        // Test-owned device; no guest memory or real display is needed to
        // prove the ordering of the fatal latch, retirement, and observer.
        (worker as unknown as { kmsBitmapRelays: Map<number, { close: typeof close }> })
            .kmsBitmapRelays.set(1, { close });
        worker.failPersistenceWriter(new Error('injected kernel failure'));
        expect(close).not.toHaveBeenCalled();
        expect(fatal).not.toHaveBeenCalled();
        vi.runAllTicks();
        await observed.promise;
        expect(close).toHaveBeenCalledOnce();
        expect(fatal).toHaveBeenCalledOnce();
        const destroyFence = worker.closeKmsBitmapRelays();
        const rejected = expect(destroyFence).rejects.toThrow('KMS bitmap retirement failed');
        pending.reject(new Error('injected display retirement failure'));
        await rejected;
        expect(diagnostic).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
            source: 'kms-bitmap-retirement', message: expect.stringContaining('KMS bitmap retirement failed'),
        }));
        await expect(worker.closeKmsBitmapRelays()).rejects.toThrow('KMS bitmap retirement failed');
    });
    it('requires exact ack and captures only a changed plane after publication', async () => {
        const s = setup();
        const images = [bitmap(), bitmap(), bitmap()];
        const create = vi.fn().mockResolvedValueOnce(images[0]).mockResolvedValueOnce(images[1]).mockResolvedValueOnce(images[2]);
        vi.stubGlobal('createImageBitmap', create);
        s.relay.present(s.canvas, s.cursor);
        s.relay.present(s.canvas, s.cursor);
        expect((await s.next()).planes).toEqual([0, 1]);
        expect(create).toHaveBeenCalledTimes(2);
        s.relay.changed(1);
        s.relay.present(s.canvas, s.cursor);
        expect(create).toHaveBeenCalledTimes(2);
        s.ack(1);
        s.relay.present(s.canvas, s.cursor);
        expect((await s.next()).planes).toEqual([1]);
        expect(create).toHaveBeenNthCalledWith(3, s.cursor);
        s.ack(2);
        s.relay.present(s.canvas, s.cursor);
        expect(create).toHaveBeenCalledTimes(3);
        await s.close();
    });
    it('preserves updates arriving while a prior native capture is unresolved', async () => {
        const s = setup();
        const one = deferred<ImageBitmap>(), two = deferred<ImageBitmap>();
        const create = vi.fn().mockReturnValueOnce(one.promise).mockReturnValueOnce(two.promise).mockResolvedValueOnce(bitmap());
        vi.stubGlobal('createImageBitmap', create);
        s.relay.present(s.canvas, s.cursor);
        s.relay.changed(0);
        one.resolve(bitmap());
        two.resolve(bitmap());
        await s.next();
        s.ack(1);
        s.relay.present(s.canvas, s.cursor);
        expect((await s.next()).planes).toEqual([0]);
        s.ack(2);
        await s.close();
    });
    it('awaits late captures, closes them, then fences the display without publishing', async () => {
        const s = setup();
        const one = deferred<ImageBitmap>(), two = deferred<ImageBitmap>();
        vi.stubGlobal('createImageBitmap', vi.fn().mockReturnValueOnce(one.promise).mockReturnValueOnce(two.promise));
        s.relay.present(s.canvas, s.cursor);
        const done = s.relay.close();
        expect(s.relay.close()).toBe(done);
        const a = bitmap(), b = bitmap();
        one.resolve(a);
        expect(s.port.postMessage).not.toHaveBeenCalled();
        two.resolve(b);
        const retire = await s.next();
        expect(retire).toEqual({ type: 'retire', sequence: 0 });
        expect(a.close).toHaveBeenCalledOnce();
        expect(b.close).toHaveBeenCalledOnce();
        expect(s.port.close).not.toHaveBeenCalled();
        s.receive({ type: 'retired', sequence: 0 });
        await done;
        expect(s.port.close).toHaveBeenCalledOnce();
    });
    it('awaits both the published frame acknowledgement and the display retirement', async () => {
        const s = setup();
        vi.stubGlobal('createImageBitmap', vi.fn().mockResolvedValue(bitmap()));
        s.relay.present(s.canvas);
        await s.next();
        const done = s.relay.close();
        expect(await s.next()).toEqual({ type: 'retire', sequence: 1 });
        s.ack(1);
        expect(s.port.close).not.toHaveBeenCalled();
        s.receive({ type: 'retired', sequence: 1 });
        await done;
        expect(s.port.close).toHaveBeenCalledOnce();
        s.relay.present(s.canvas);
        expect(s.port.postMessage).toHaveBeenCalledTimes(2);
    });
    it.each(['reject', 'throw'])('releases a successful sibling after native capture %s', async (kind) => {
        const s = setup();
        const image = bitmap();
        vi.stubGlobal('createImageBitmap', vi.fn().mockImplementationOnce(() => { if (kind === 'throw')
            throw Error('capture refused'); return Promise.reject(Error('capture refused')); }).mockResolvedValueOnce(image));
        s.relay.present(s.canvas, s.cursor);
        await s.error.promise;
        const done = s.relay.close();
        const rejected = expect(done).rejects.toThrow('capture failed');
        expect(await s.next()).toEqual({ type: 'retire', sequence: 0 });
        expect(image.close).toHaveBeenCalledOnce();
        s.receive({ type: 'retired', sequence: 0 });
        await rejected;
    });
    it('releases both images after frame transfer refusal and preserves the failure', async () => {
        const s = setup();
        const a = bitmap(), b = bitmap();
        vi.stubGlobal('createImageBitmap', vi.fn().mockResolvedValueOnce(a).mockResolvedValueOnce(b));
        const original = s.port.postMessage.getMockImplementation()!;
        s.port.postMessage.mockImplementation((packet, transfer) => { if (packet.type === 'frame')
            throw Error('port refused'); return original(packet, transfer); });
        s.relay.present(s.canvas, s.cursor);
        await s.error.promise;
        const rejected = expect(s.relay.close()).rejects.toThrow('transfer failed');
        expect(await s.next()).toEqual({ type: 'retire', sequence: 0 });
        s.receive({ type: 'retired', sequence: 0 });
        await rejected;
        expect(a.close).toHaveBeenCalledOnce();
        expect(b.close).toHaveBeenCalledOnce();
    });
    it('refuses an acknowledgement before native capture has published the sequence', async () => {
        const s = setup(), capture = deferred<ImageBitmap>();
        vi.stubGlobal('createImageBitmap', vi.fn().mockReturnValue(capture.promise));
        s.relay.present(s.canvas);
        s.ack(1);
        await s.error.promise;
        const rejected = expect(s.relay.close()).rejects.toThrow('acknowledgement');
        const frame = bitmap();
        capture.resolve(frame);
        expect(await s.next()).toEqual({ type: 'retire', sequence: 0 });
        s.receive({ type: 'retired', sequence: 0 });
        await rejected;
        expect(frame.close).toHaveBeenCalledOnce();
    });
    it('refuses a duplicate acknowledgement without admitting another frame', async () => {
        const s = setup();
        vi.stubGlobal('createImageBitmap', vi.fn().mockResolvedValue(bitmap()));
        s.relay.present(s.canvas);
        await s.next();
        s.ack(1);
        s.ack(1);
        await s.error.promise;
        const rejected = expect(s.relay.close()).rejects.toThrow('acknowledgement');
        const retire = await s.next();
        s.receive({ type: 'retired', sequence: retire.sequence });
        await rejected;
        s.relay.changed(0);
        s.relay.present(s.canvas);
        expect(s.port.postMessage).toHaveBeenCalledTimes(2);
    });
    it('refuses an extent beyond the bounded device before native capture', async () => {
        const s = setup();
        const create = vi.fn();
        vi.stubGlobal('createImageBitmap', create);
        s.relay.present({ width: 3841, height: 2160 } as OffscreenCanvas);
        await s.error.promise;
        const rejected = expect(s.relay.close()).rejects.toThrow('extent');
        await s.next();
        s.receive({ type: 'retired', sequence: 0 });
        await rejected;
        expect(create).not.toHaveBeenCalled();
    });
    it('reports missing retirement and still closes a capture resolving after containment', async () => {
        const s = setup(), capture = deferred<ImageBitmap>();
        vi.stubGlobal('createImageBitmap', vi.fn().mockReturnValue(capture.promise));
        s.relay.present(s.canvas);
        const rejected = expect(s.relay.close()).rejects.toThrow('not acknowledged');
        await vi.advanceTimersByTimeAsync(3000);
        await rejected;
        expect(s.fail).toHaveBeenCalledOnce();
        const late = bitmap();
        capture.resolve(late);
        await lateCaptureClosed(late);
        expect(s.port.postMessage).not.toHaveBeenCalled();
        expect(s.port.close).toHaveBeenCalledOnce();
    });
    it.each([{ type: 'retired', sequence: 7 }, { type: 'retired', sequence: 0 }])('does not accept a stale or premature retirement receipt %j', async (receipt) => {
        const s = setup();
        s.receive(receipt);
        await s.error.promise;
        const rejected = expect(s.relay.close()).rejects.toThrow('acknowledgement');
        await s.next();
        s.receive({ type: 'retired', sequence: 0 });
        await rejected;
    });
});
async function lateCaptureClosed(frame: ImageBitmap) {
    // The mock close is itself the completion event, not a guessed microtask count.
    const closed = deferred<void>();
    (frame.close as ReturnType<typeof vi.fn>).mockImplementation(() => closed.resolve());
    await closed.promise;
}
describe('display consumption and exact retirement', () => {
    class Bitmap {
        width = 3072;
        height = 1728;
        close = vi.fn();
    }
    function display() {
        vi.stubGlobal('ImageBitmap', Bitmap);
        const contexts = [{ transferFromImageBitmap: vi.fn() }, { transferFromImageBitmap: vi.fn() }];
        const canvases = contexts.map(context => ({ width: 1280, height: 720, getContext: () => context }));
        const port = { onmessage: null as ((event: any) => void) | null, onmessageerror: null as (() => void) | null, start: vi.fn(), close: vi.fn(), postMessage: vi.fn() };
        attachKmsBitmapDisplay(canvases as unknown as OffscreenCanvas[], port as unknown as MessagePort);
        expect(port.postMessage).toHaveBeenCalledExactlyOnceWith({type: 'ready'});
        port.postMessage.mockClear();
        return { contexts, canvases, port, send: (data: any) => port.onmessage?.({ data }) };
    }
    it('consumes both planes before acknowledgement, clears both before retirement', () => {
        const s = display(), frames = [new Bitmap(), new Bitmap()];
        s.send({ type: 'frame', sequence: 1, planes: [0, 1], frames });
        expect(s.port.postMessage).toHaveBeenLastCalledWith({ type: 'ack', sequence: 1 });
        for (let i = 0; i < 2; i++) {
            expect(s.contexts[i].transferFromImageBitmap).toHaveBeenCalledWith(frames[i]);
            expect(frames[i].close).toHaveBeenCalledOnce();
            expect(s.canvases[i].width).toBe(3072);
        }
        s.send({ type: 'retire', sequence: 1 });
        expect(s.port.postMessage).toHaveBeenLastCalledWith({ type: 'retired', sequence: 1 });
        for (const context of s.contexts)
            expect(context.transferFromImageBitmap).toHaveBeenLastCalledWith(null);
        expect(s.port.onmessage).toBeNull();
        expect(s.port.close).toHaveBeenCalledOnce();
    });
    it.each(['Chrome', 'HeadlessChrome'])('replaces and retires both software planes on macOS %s', browser => {
        vi.stubGlobal('navigator', { userAgent: `Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) ${browser}/153.0.0.0` });
        vi.stubGlobal('ImageBitmap', Bitmap);
        const contexts = [0, 1].map(() => ({ drawImage: vi.fn(), clearRect: vi.fn(), globalCompositeOperation: '' }));
        const canvases = contexts.map(context => ({ width: 1280, height: 720, getContext: vi.fn(() => context) }));
        const packets: { type: string; sequence?: number }[] = [];
        const port = {
            onmessage: null as ((event: { data: unknown }) => void) | null,
            onmessageerror: null,
            start: vi.fn(),
            close: vi.fn(),
            postMessage: (packet: { type: string; sequence?: number }) => packets.push(packet),
        };
        attachKmsBitmapDisplay(canvases as unknown as OffscreenCanvas[], port as unknown as MessagePort);
        const frames = [new Bitmap(), new Bitmap()];
        port.onmessage?.({ data: { type: 'frame', sequence: 1, planes: [0, 1], frames } });
        expect(packets).toEqual([{ type: 'ready' }, { type: 'ack', sequence: 1 }]);
        for (const [plane, context] of contexts.entries()) {
            expect(canvases[plane].getContext).toHaveBeenCalledWith('2d', { willReadFrequently: true });
            expect(context.globalCompositeOperation).toBe('copy');
            expect(context.drawImage).toHaveBeenCalledOnce();
            expect(context.drawImage).toHaveBeenCalledWith(frames[plane], 0, 0);
            expect(frames[plane].close).toHaveBeenCalledOnce();
        }
        port.onmessage?.({ data: { type: 'retire', sequence: 1 } });
        for (const context of contexts) expect(context.clearRect).toHaveBeenCalledWith(0, 0, 3072, 1728);
        expect(packets.at(-1)).toEqual({ type: 'retired', sequence: 1 });
        expect(port.close).toHaveBeenCalledOnce();
    });
    it('retires a never-painted display with sequence zero', () => { const s = display(); s.send({ type: 'retire', sequence: 0 }); expect(s.port.postMessage).toHaveBeenCalledWith({ type: 'retired', sequence: 0 }); });
    it('rejects mismatched retirement without acknowledging or dropping the owner', () => { const s = display(); expect(() => s.send({ type: 'retire', sequence: 1 })).toThrow('retirement sequence'); expect(s.port.close).not.toHaveBeenCalled(); expect(s.port.postMessage).not.toHaveBeenCalled(); });
    it.each(['duplicate-plane', 'oversize', 'wrong-sequence'])('releases malformed bundle siblings and never partially displays %s', kind => {
        const s = display(), frames = [new Bitmap(), new Bitmap()];
        if (kind === 'oversize')
            frames[1].width = 3841;
        expect(() => s.send({ type: 'frame', sequence: kind === 'wrong-sequence' ? 2 : 1, planes: kind === 'duplicate-plane' ? [0, 0] : [0, 1], frames })).toThrow('Invalid KMS bitmap');
        for (const context of s.contexts)
            expect(context.transferFromImageBitmap).not.toHaveBeenCalled();
        for (const frame of frames)
            expect(frame.close).toHaveBeenCalledOnce();
        expect(s.port.postMessage).not.toHaveBeenCalled();
    });
    it('releases an unconsumed sibling when native display transfer fails', () => {
        const s = display(), frames = [new Bitmap(), new Bitmap()];
        s.contexts[0].transferFromImageBitmap.mockImplementation(() => { throw Error('display refused'); });
        expect(() => s.send({ type: 'frame', sequence: 1, planes: [0, 1], frames })).toThrow('display refused');
        for (const frame of frames)
            expect(frame.close).toHaveBeenCalledOnce();
        expect(s.port.postMessage).not.toHaveBeenCalled();
    });
});


describe('restored KMS capture errors', () => {
    it('waits for a native loss event before deferring a failed read', async () => {
        const canvas = new EventTarget();
        const gl = { isContextLost: () => false } as WebGL2RenderingContext;
        const error = new Error('native read failed');
        const pending = confirmLossAfterCaptureError(canvas as OffscreenCanvas, gl, error);
        canvas.dispatchEvent(new Event('webglcontextlost'));
        await expect(pending).resolves.toBeNull();
    });
    it('preserves the error when the renderer stays live', async () => {
        const canvas = new EventTarget();
        const gl = { isContextLost: () => false } as WebGL2RenderingContext;
        const error = new Error('native read failed');
        const rejected = expect(confirmLossAfterCaptureError(canvas as OffscreenCanvas, gl, error)).rejects.toBe(error);
        await vi.runAllTimersAsync();
        await rejected;
    });
});

describe('KMS display module bootstrap ownership', () => {
    function setupBootstrap() {
        const ports = [{ close: vi.fn() }, { close: vi.fn() }];
        vi.stubGlobal('MessageChannel', class {
            port1 = ports[0]; port2 = ports[1];
        });
        const worker = { onmessage: null, onerror: null, onmessageerror: null,
            postMessage: vi.fn(), terminate: vi.fn() } as unknown as Worker;
        let active = true;
        const attach = vi.fn(), fail = vi.fn();
        const canvases = [{ width: 640, height: 480 }] as OffscreenCanvas[];
        const owned = startKmsBitmapDisplay(worker, canvases, () => active, attach, fail);
        const receive = worker.onmessage!.bind(worker);
        return { worker, attach, fail, owned, ports, canvases,
            deactivate: () => { active = false; },
            loaded: () => receive({ data: { type: 'loaded' } } as MessageEvent) };
    }
    it('does not start the kernel relay while display module loading exceeds its receipt deadline', async () => {
        const s = setupBootstrap();
        await vi.advanceTimersByTimeAsync(5000);
        expect(s.attach).not.toHaveBeenCalled();
        expect(s.worker.postMessage).not.toHaveBeenCalled();
        expect(s.fail).not.toHaveBeenCalled();
        s.loaded();
        expect(s.worker.postMessage).toHaveBeenCalledExactlyOnceWith(
            { canvases: s.canvases, port: s.ports[0] }, [...s.canvases, s.ports[0]]);
        expect(s.attach).toHaveBeenCalledExactlyOnceWith(s.ports[1]);
        await vi.advanceTimersByTimeAsync(30_000);
        expect(s.fail).not.toHaveBeenCalled();
        s.owned.terminate(); s.owned.terminate();
        expect(s.worker.terminate).toHaveBeenCalledOnce();
    });
    it('cancels a pending or queued bootstrap without publishing device authority after shutdown', () => {
        const s = setupBootstrap();
        s.deactivate();
        s.owned.terminate();
        s.loaded();
        expect(s.attach).not.toHaveBeenCalled();
        expect(s.worker.postMessage).not.toHaveBeenCalled();
        expect(s.worker.terminate).toHaveBeenCalledOnce();
        expect(s.ports.every(port => port.close.mock.calls.length === 1)).toBe(true);
        expect(s.fail).not.toHaveBeenCalled();
    });
    it('checks host activity again when module loading completes', () => {
        const s = setupBootstrap(); s.deactivate(); s.loaded();
        expect(s.attach).not.toHaveBeenCalled();
        expect(s.worker.postMessage).not.toHaveBeenCalled();
        expect(s.worker.terminate).toHaveBeenCalledOnce();
        expect(s.fail).not.toHaveBeenCalled();
    });
    it('bounds failed module loading separately and rejects its late receipt', async () => {
        const s = setupBootstrap();
        await vi.advanceTimersByTimeAsync(30_000);
        expect(s.fail).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ message: 'KMS bitmap display module did not load' }));
        s.loaded();
        expect(s.attach).not.toHaveBeenCalled();
        expect(s.worker.terminate).toHaveBeenCalledOnce();
    });
});
