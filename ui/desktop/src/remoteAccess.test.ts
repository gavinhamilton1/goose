import type { ChildProcessWithoutNullStreams } from 'node:child_process';
import { EventEmitter } from 'node:events';
import { PassThrough } from 'node:stream';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { RemoteAccess, type PairingApproval } from './remoteAccess';

class FakeGoose extends EventEmitter {
  stdin = new PassThrough();
  stdout = new PassThrough();
  stderr = new PassThrough();
  kill = vi.fn();

  tell(event: object) {
    this.stdout.write(`${JSON.stringify(event)}\n`);
  }

  commands(): Array<Record<string, unknown>> {
    const text = (this.stdin.read() as Uint8Array | null)?.toString() ?? '';
    return text
      .split('\n')
      .filter(Boolean)
      .map((line) => JSON.parse(line));
  }

  exit() {
    this.stdout.end();
    this.emit('close', 0);
  }
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 5));
const config = { relay: 'wss://relay.test', folder: '/work' };
const code = { type: 'pairing_code', code: 'secret', picture: '<svg/>', lifetimeSeconds: 120 };
const request = { type: 'approval', id: 7, label: 'Phone', number: '123 456' };

describe('RemoteAccess', () => {
  let goose: FakeGoose;
  let answer: (allow: boolean) => void;
  const launch = vi.fn();
  const approve = vi.fn();
  const logger = { info: vi.fn(), error: vi.fn() };
  let remote: RemoteAccess;

  beforeEach(() => {
    vi.clearAllMocks();
    goose = new FakeGoose();
    launch.mockResolvedValue(goose as unknown as ChildProcessWithoutNullStreams);
    approve.mockImplementation(
      (_request: PairingApproval, signal: globalThis.AbortSignal) =>
        new Promise<boolean>((resolve) => {
          answer = resolve;
          signal.addEventListener('abort', () => resolve(true));
        })
    );
    remote = new RemoteAccess({ config, launch, approve, onChange: vi.fn(), logger });
  });

  const startOnline = async () => {
    await remote.start();
    goose.tell({ type: 'relay', online: true });
    await settle();
  };

  const startPairing = async () => {
    await startOnline();
    remote.pair();
    goose.tell({ ...code, attempt: 1 });
    await settle();
    goose.commands();
  };

  it('follows the relay, the phones and a turn-off', async () => {
    await startOnline();
    expect(launch).toHaveBeenCalledExactlyOnceWith(config);
    const phones = [{ id: 'a', label: 'Phone', connected: true }];
    goose.tell({ type: 'phones', phones });
    await settle();
    expect(remote.state).toMatchObject({ status: 'online', phones });

    const stopped = remote.stop();
    expect(remote.state).toMatchObject({ status: 'stopping', phones: [] });
    expect(goose.stdin.writableEnded).toBe(true);
    goose.exit();
    await stopped;
    expect(remote.state).toMatchObject({ status: 'off', error: null });
  });

  it('stops goose if turned off while it launches', async () => {
    let launched: (goose: FakeGoose) => void = () => {};
    launch.mockReturnValue(new Promise((resolve) => (launched = resolve)));
    const starting = remote.start();
    void remote.stop();
    launched(goose);
    await starting;
    expect(goose.stdin.writableEnded).toBe(true);
    goose.exit();
    expect(remote.state.status).toBe('off');
  });

  it('reports why goose stopped and can start again', async () => {
    await startOnline();
    goose.tell({ type: 'failed', message: 'a task would not stop' });
    await settle();
    goose.exit();
    expect(remote.state).toMatchObject({ status: 'failed', error: 'a task would not stop' });

    goose = new FakeGoose();
    launch.mockResolvedValue(goose);
    await startOnline();
    expect(remote.state).toMatchObject({ status: 'online', error: null });
  });

  it.each([true, false])(
    'sends the owner’s answer (%s) for the request asked about',
    async (allow) => {
      await startPairing();
      expect(remote.state.pairing).toMatchObject({ step: 'ready', code: 'secret' });
      goose.tell(request);
      await settle();
      expect(approve.mock.calls[0][0]).toEqual({ label: 'Phone', number: '123 456' });
      expect(remote.state.pairing).toEqual({ step: 'approving', label: 'Phone' });
      expect(goose.commands()).toEqual([]);

      answer(allow);
      await settle();
      expect(goose.commands()).toEqual([{ type: 'answer', id: 7, allow }]);
      goose.tell({ type: 'approval_ended', id: 7 });
      await settle();
      expect(remote.state.pairing).toBeNull();
    }
  );

  it.each([
    ['cancelled', () => remote.cancelPairing()],
    ['timed out', () => goose.tell({ type: 'approval_ended', id: 7 })],
    ['replaced', () => goose.tell({ ...request, id: 8 })],
  ])('never allows a request that was %s, whatever the dialog says', async (_name, close) => {
    await startPairing();
    goose.tell(request);
    await settle();
    close();
    await settle();
    const answers = goose.commands().filter((command) => command.type === 'answer');
    expect(answers).toEqual([{ type: 'answer', id: 7, allow: false }]);
  });

  it('refuses a phone when no pairing is open, without asking', async () => {
    await startOnline();
    goose.tell(request);
    await settle();
    expect(approve).not.toHaveBeenCalled();
    expect(goose.commands()).toEqual([{ type: 'answer', id: 7, allow: false }]);
  });

  it('ignores a code from an earlier attempt', async () => {
    await startOnline();
    remote.pair();
    remote.cancelPairing();
    remote.pair();
    goose.tell({ ...code, attempt: 1 });
    goose.tell({ type: 'pairing_failed', attempt: 1, message: 'replaced' });
    await settle();
    expect(remote.state.pairing).toEqual({ step: 'preparing' });
    goose.tell({ ...code, attempt: 2 });
    await settle();
    expect(remote.state.pairing).toMatchObject({ step: 'ready' });
  });

  it('revokes only known phones, and is configured only while off', async () => {
    await startOnline();
    goose.tell({ type: 'phones', phones: [{ id: 'a', label: 'Phone', connected: false }] });
    await settle();
    remote.revoke('b');
    remote.revoke('a');
    expect(goose.commands()).toEqual([{ type: 'revoke', id: 'a' }]);
    expect(() => remote.configure(config)).toThrow();
  });
});
