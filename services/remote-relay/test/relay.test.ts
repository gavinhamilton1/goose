import { env, runDurableObjectAlarm, runInDurableObject } from 'cloudflare:test';
import { describe, expect, it, vi } from 'vitest';
import { Budget } from '../src/budget';
import { CONNECTIONS } from '../src/guard';
import worker, { addressGroup } from '../src/index';
import type { Env } from '../src/index';
import {
  CLOSE,
  CONTROL_MESSAGES,
  FORGET_AFTER_MS,
  HANDSHAKE_TIMEOUT_MS,
  MAX_FRAME_BYTES,
  MAX_PENDING,
  MAX_SOCKETS,
} from '../src/room';

const testEnv = env as unknown as Env;
const hex = (bytes: ArrayBuffer) =>
  [...new Uint8Array(bytes)].map((b) => b.toString(16).padStart(2, '0')).join('');

interface Keys {
  pair: CryptoKeyPair;
  key: string;
  hostId: string;
}

async function keys(): Promise<Keys> {
  const pair = (await crypto.subtle.generateKey('Ed25519', true, [
    'sign',
    'verify',
  ])) as CryptoKeyPair;
  const raw = (await crypto.subtle.exportKey('raw', pair.publicKey)) as ArrayBuffer;
  return { pair, key: hex(raw), hostId: hex(await crypto.subtle.digest('SHA-256', raw)) };
}

const call = (path: string, headers: Record<string, string> = { Upgrade: 'websocket' }) => {
  // A new address each time, so tests don't use up each other's allowance.
  const from = { 'CF-Connecting-IP': crypto.randomUUID(), ...headers };
  return worker.fetch(new Request(`https://relay.test${path}`, { headers: from }), testEnv);
};

const roomOf = (host: { hostId: string }) =>
  testEnv.RELAY_ROOM.get(testEnv.RELAY_ROOM.idFromName(host.hostId));

/** Leaves this much of a laptop's allowance. */
const leave = (host: Keys, budget: 'messages' | 'bytes', left: number) =>
  runInDurableObject(roomOf(host), (room) => {
    Object.assign((room as unknown as Record<string, object>)[budget], { left, at: Date.now() });
  });

class Client {
  private queue: unknown[] = [];
  private wake: (() => void)[] = [];

  constructor(readonly ws: WebSocket) {
    ws.binaryType = 'arraybuffer';
    ws.addEventListener('message', ({ data }) =>
      this.push(typeof data === 'string' ? JSON.parse(data) : data)
    );
    ws.addEventListener('close', ({ code }) => this.push({ closed: code }));
    ws.accept();
  }

  private push(item: unknown) {
    this.queue.push(item);
    this.wake.splice(0).forEach((resolve) => resolve());
  }

  async next<T = Record<string, unknown>>(): Promise<T> {
    while (this.queue.length === 0) await new Promise<void>((r) => this.wake.push(r));
    return this.queue.shift() as T;
  }
}

async function open(path: string): Promise<Client> {
  const response = await call(path);
  expect(response.status).toBe(101);
  return new Client(response.webSocket!);
}

async function auth(
  client: Client,
  role: string,
  hostId: string,
  who: Keys,
  extra: object = {}
): Promise<string> {
  const { nonce, conn } = await client.next<{ nonce: string; conn: string }>();
  const message = `goose-remote-relay-v1|${role}|${hostId}|${conn}|${nonce}`;
  const sig = await crypto.subtle.sign(
    'Ed25519',
    who.pair.privateKey,
    new TextEncoder().encode(message)
  );
  client.ws.send(JSON.stringify({ key: who.key, sig: hex(sig), ...extra }));
  return conn;
}

async function online(host: Keys, devices: Keys[] = []): Promise<Client> {
  const control = await open(`/v1/hosts/${host.hostId}/control`);
  await auth(control, 'control', host.hostId, host);
  expect(await control.next()).toEqual({ t: 'ok' });
  control.ws.send(JSON.stringify({ t: 'devices', keys: devices.map((d) => d.key) }));
  expect(await control.next()).toEqual({ t: 'devices_ok' });
  return control;
}

async function spliced(host: Keys, control: Client, device: Keys) {
  const phone = await open(`/v1/hosts/${host.hostId}/device`);
  await auth(phone, 'device', host.hostId, device);
  const { t, conn } = await control.next<{ t: string; conn: string }>();
  expect(t).toBe('open');
  const leg = await open(`/v1/hosts/${host.hostId}/legs/${conn}`);
  await auth(leg, 'leg', host.hostId, host);
  expect(await leg.next()).toEqual({ t: 'ready' });
  expect(await phone.next()).toEqual({ t: 'ready' });
  return { phone, leg };
}

describe('routing', () => {
  it('rejects unknown paths, plain HTTP and browsers', async () => {
    const id = 'a'.repeat(64);
    expect((await call('/v1/hosts/short/control')).status).toBe(404);
    expect((await call(`/v1/hosts/${id}/admin`)).status).toBe(404);
    expect((await call(`/v1/hosts/${id}/control`, {})).status).toBe(426);
    const page = { Upgrade: 'websocket', Origin: 'https://evil.test' };
    expect((await call(`/v1/hosts/${id}/control`, page)).status).toBe(403);
  });
});

describe('authentication', () => {
  it('refuses a control socket signed by another key', async () => {
    const [host, attacker] = [await keys(), await keys()];
    const control = await open(`/v1/hosts/${host.hostId}/control`);
    await auth(control, 'control', host.hostId, attacker);
    expect(await control.next()).toEqual({ closed: CLOSE.unauthorized });
  });

  it('refuses a signature made for another role', async () => {
    const host = await keys();
    const control = await open(`/v1/hosts/${host.hostId}/control`);
    await auth(control, 'device', host.hostId, host);
    expect(await control.next()).toEqual({ closed: CLOSE.unauthorized });
  });

  it('refuses unknown and removed devices', async () => {
    const [host, device] = [await keys(), await keys()];
    const control = await online(host, [device]);
    const { phone } = await spliced(host, control, device);
    control.ws.send(JSON.stringify({ t: 'devices', keys: [] }));
    expect(await phone.next()).toEqual({ closed: CLOSE.revoked });

    const again = await open(`/v1/hosts/${host.hostId}/device`);
    await auth(again, 'device', host.hostId, device);
    expect(await again.next()).toEqual({ closed: CLOSE.unauthorized });
  });

  it('honours a pairing ticket once', async () => {
    const [host, device] = [await keys(), await keys()];
    const control = await online(host);
    const ticket = crypto.getRandomValues(new Uint8Array(32));
    const hash = hex(await crypto.subtle.digest('SHA-256', ticket));
    control.ws.send(JSON.stringify({ t: 'ticket', hash, ttlMs: 60_000 }));
    expect(await control.next()).toEqual({ t: 'ticket_ok' });

    const first = await open(`/v1/hosts/${host.hostId}/device`);
    await auth(first, 'device', host.hostId, device, { ticket: hex(ticket.buffer) });
    expect(await control.next()).toMatchObject({ t: 'open' });
    const second = await open(`/v1/hosts/${host.hostId}/device`);
    await auth(second, 'device', host.hostId, await keys(), { ticket: hex(ticket.buffer) });
    expect(await second.next()).toEqual({ closed: CLOSE.unauthorized });
  });

  it('refuses an expired ticket', async () => {
    const [host, device] = [await keys(), await keys()];
    const control = await online(host);
    const ticket = crypto.getRandomValues(new Uint8Array(32));
    const hash = hex(await crypto.subtle.digest('SHA-256', ticket));
    control.ws.send(JSON.stringify({ t: 'ticket', hash, ttlMs: 0 }));
    await control.next();
    const phone = await open(`/v1/hosts/${host.hostId}/device`);
    await auth(phone, 'device', host.hostId, device, { ticket: hex(ticket.buffer) });
    expect(await phone.next()).toEqual({ closed: CLOSE.unauthorized });
  });
});

describe('relaying', () => {
  it('copies frames unchanged and closes both ends together', async () => {
    const [host, device] = [await keys(), await keys()];
    const control = await online(host, [device]);
    const { phone, leg } = await spliced(host, control, device);
    phone.ws.send(Uint8Array.of(0, 1, 2, 3));
    expect(new Uint8Array(await leg.next<ArrayBuffer>())).toEqual(Uint8Array.of(0, 1, 2, 3));
    leg.ws.send(Uint8Array.of(0, 9));
    expect(new Uint8Array(await phone.next<ArrayBuffer>())).toEqual(Uint8Array.of(0, 9));
    phone.ws.close(1000);
    expect(await leg.next()).toEqual({ closed: CLOSE.peerClosed });
  });

  it('keeps two phones apart', async () => {
    const [host, a, b] = [await keys(), await keys(), await keys()];
    const control = await online(host, [a, b]);
    const first = await spliced(host, control, a);
    const second = await spliced(host, control, b);
    first.phone.ws.send(Uint8Array.of(0, 1));
    second.phone.ws.send(Uint8Array.of(0, 2));
    expect(new Uint8Array(await first.leg.next<ArrayBuffer>())).toEqual(Uint8Array.of(0, 1));
    expect(new Uint8Array(await second.leg.next<ArrayBuffer>())).toEqual(Uint8Array.of(0, 2));
  });

  it('cuts a sender whose peer stops acknowledging', async () => {
    const [host, device] = [await keys(), await keys()];
    const control = await online(host, [device]);
    const { phone } = await spliced(host, control, device);
    for (let i = 0; i < 40; i++) phone.ws.send(new Uint8Array(MAX_FRAME_BYTES));
    expect(await phone.next()).toEqual({ closed: CLOSE.tooSlow });
  });

  it('refuses oversized frames', async () => {
    const [host, device] = [await keys(), await keys()];
    const control = await online(host, [device]);
    const { phone } = await spliced(host, control, device);
    phone.ws.send(new Uint8Array(MAX_FRAME_BYTES + 1));
    expect(await phone.next()).toEqual({ closed: CLOSE.protocol });
  });

  it('says so when the laptop is offline', async () => {
    const [host, device] = [await keys(), await keys()];
    const control = await online(host, [device]);
    control.ws.close(1000);
    await vi.waitFor(async () => {
      const phone = await open(`/v1/hosts/${host.hostId}/device`);
      await auth(phone, 'device', host.hostId, device);
      expect(await phone.next()).toEqual({ closed: CLOSE.hostOffline });
    });
  });
});

describe('limits', () => {
  it('drops sockets that never authenticate', async () => {
    const { hostId } = await keys();
    const idle = await open(`/v1/hosts/${hostId}/control`);
    await idle.next();
    const room = roomOf({ hostId });
    await runInDurableObject(room, (_, state) => {
      for (const ws of state.getWebSockets()) {
        const a = ws.deserializeAttachment();
        ws.serializeAttachment({ ...a, since: a.since - HANDSHAKE_TIMEOUT_MS });
      }
    });
    await runDurableObjectAlarm(room);
    expect(await idle.next()).toEqual({ closed: CLOSE.timeout });
  });

  it('lets the owner in while strangers flood the laptop', async () => {
    const [host, device] = [await keys(), await keys()];
    const strangers = [];
    for (let i = 0; i < MAX_PENDING * 3; i++) {
      strangers.push(await open(`/v1/hosts/${host.hostId}/control`));
    }
    await strangers[0].next();
    expect(await strangers[0].next()).toEqual({ closed: CLOSE.busy });
    await runInDurableObject(roomOf(host), (_, state) => {
      const waiting = state.getWebSockets().filter((ws) => ws.readyState === WebSocket.OPEN);
      expect(waiting.length).toBe(MAX_PENDING);
    });
    const control = await online(host, [device]);
    const { phone, leg } = await spliced(host, control, device);
    for (let i = 0; i < MAX_PENDING * 2; i++) await open(`/v1/hosts/${host.hostId}/device`);
    phone.ws.send(Uint8Array.of(0, 7));
    expect(new Uint8Array(await leg.next<ArrayBuffer>())).toEqual(Uint8Array.of(0, 7));
  });

  it('caps signed-in sockets per laptop', async () => {
    const [host, device] = [await keys(), await keys()];
    const control = await online(host, [device]);
    for (let used = 1; used + 2 <= MAX_SOCKETS; used += 2) await spliced(host, control, device);
    const phone = await open(`/v1/hosts/${host.hostId}/device`);
    await auth(phone, 'device', host.hostId, device);
    expect(await phone.next()).toEqual({ closed: CLOSE.busy });
  });

  it.each([
    ['messages', 1],
    ['bytes', 10],
  ] as const)('stops a laptop that has used up its %s', async (budget, left) => {
    const [host, device] = [await keys(), await keys()];
    const control = await online(host, [device]);
    const { phone, leg } = await spliced(host, control, device);
    await leave(host, budget, left);
    phone.ws.send(Uint8Array.of(0, 1));
    expect(new Uint8Array(await leg.next<ArrayBuffer>())).toEqual(Uint8Array.of(0, 1));
    phone.ws.send(new Uint8Array(1000));
    expect(await phone.next()).toEqual({ closed: CLOSE.busy });
    expect(await leg.next()).toEqual({ closed: CLOSE.busy });

    const again = await open(`/v1/hosts/${host.hostId}/device`);
    await auth(again, 'device', host.hostId, device);
    expect(await again.next()).toEqual({ closed: CLOSE.busy });

    await leave(host, budget, 50_000_000);
    await spliced(host, control, device);
  });

  it('limits messages from the laptop to the relay', async () => {
    const control = await online(await keys());
    for (let i = 1; i < CONTROL_MESSAGES.burst; i++) {
      control.ws.send(JSON.stringify({ t: 'devices', keys: [] }));
      expect(await control.next()).toEqual({ t: 'devices_ok' });
    }
    control.ws.send(JSON.stringify({ t: 'devices', keys: [] }));
    expect(await control.next()).toEqual({ closed: CLOSE.busy });
  });

  it('forgets an absent laptop, but not one that is online', async () => {
    const [host, device] = [await keys(), await keys()];
    const control = await online(host, [device]);
    const room = roomOf(host);
    const stored = () =>
      runInDurableObject(room, (_, state) => [...state.storage.kv.list()].map(([key]) => key));
    await runInDurableObject(room, (_, state) => state.storage.setAlarm(Date.now() + 60_000));
    await runDurableObjectAlarm(room);
    expect(await stored()).toContain('devices');

    control.ws.close(1000);
    await vi.waitFor(async () => expect(await stored()).toContain('forgetAt'));
    await runInDurableObject(room, async (_, state) => {
      expect(await state.storage.getAlarm()).toBeGreaterThan(Date.now() + FORGET_AFTER_MS / 2);
      state.storage.kv.put('forgetAt', Date.now());
    });
    await runDurableObjectAlarm(room);
    expect(await stored()).toEqual([]);

    const phone = await open(`/v1/hosts/${host.hostId}/device`);
    await auth(phone, 'device', host.hostId, device);
    expect(await phone.next()).toEqual({ closed: CLOSE.hostOffline });
    const back = await online(host, [device]);
    await spliced(host, back, device);
    back.ws.close(1000);
    await vi.waitFor(async () => expect(await stored()).toContain('forgetAt'));
    await online(host, [device]);
    expect(await stored()).not.toContain('forgetAt');
  });

  it('limits connections per address without waking the laptop', async () => {
    const flood = async (address: string) => {
      const { hostId } = await keys();
      return call(`/v1/hosts/${hostId}/control`, {
        Upgrade: 'websocket',
        'CF-Connecting-IP': address,
      });
    };
    let refused = 0;
    for (let i = 0; i < 200; i++) {
      const { status } = await flood(`2001:db8::${i.toString(16)}`);
      if (status === 429) refused++;
    }
    expect(200 - refused).toBeGreaterThanOrEqual(CONNECTIONS.burst);
    expect(200 - refused).toBeLessThan(CONNECTIONS.burst + 10);
    expect((await flood('2001:db8:0:1::')).status).toBe(101);

    const guard = testEnv.ADDRESS_GUARD.get(testEnv.ADDRESS_GUARD.idFromName('2001:db8:0:0'));
    await runInDurableObject(guard, async (guard, state) => {
      expect(await guard.admit()).toBe(false);
      Object.assign((guard as unknown as { connections: object }).connections, { left: 100 });
      expect(await state.storage.getAlarm()).not.toBeNull();
    });
    // Still refused without asking the guard, which would now say yes.
    expect((await flood('2001:db8::1')).status).toBe(429);

    await runDurableObjectAlarm(guard);
    const stored = () => runInDurableObject(guard, (_, s) => [...s.storage.kv.list()].length);
    expect(await stored()).toBe(1);
    await runInDurableObject(guard, (guard) => {
      Object.assign((guard as unknown as { connections: object }).connections, { left: 120 });
    });
    await runDurableObjectAlarm(guard);
    expect(await stored()).toBe(0);
  });

  it('refuses connections when it cannot count them', async () => {
    const broken = { idFromName: () => '', get: () => ({ admit: () => Promise.reject('down') }) };
    const request = new Request(`https://relay.test/v1/hosts/${'c'.repeat(64)}/control`, {
      headers: { Upgrade: 'websocket', 'CF-Connecting-IP': '192.0.2.9' },
    });
    const withBroken = { ...testEnv, ADDRESS_GUARD: broken } as unknown as Env;
    expect((await worker.fetch(request, withBroken)).status).toBe(429);
  });

  it('counts one IPv6 network as one address', () => {
    expect(addressGroup('192.0.2.1')).toBe('192.0.2.1');
    expect(addressGroup('2001:db8:1:2:3:4:5:6')).toBe('2001:db8:1:2');
    expect(addressGroup('2001:db8:1:2::9')).toBe('2001:db8:1:2');
    expect(addressGroup('2001:0db8:1:2:ffff::')).toBe('2001:db8:1:2');
    expect(addressGroup('2001:db8::1')).toBe('2001:db8:0:0');
    expect(addressGroup('::1')).toBe('0:0:0:0');
  });
});

describe('budget', () => {
  const rate = { burst: 100, perSecond: 10 };
  const store = () => {
    const values = new Map<string, unknown>();
    return {
      get: (key: string) => values.get(key),
      put: (key: string, value: unknown) => void values.set(key, value),
    } as unknown as SyncKvStorage;
  };

  it('refills over time, up to the burst', () => {
    vi.useFakeTimers();
    try {
      const budget = new Budget(store(), 'b', rate);
      expect(budget.spend(100)).toBe(true);
      expect(budget.spend(1)).toBe(false);
      vi.advanceTimersByTime(400);
      expect(budget.hasReserve()).toBe(false);
      vi.advanceTimersByTime(100);
      expect(budget.hasReserve()).toBe(true);
      expect(budget.spend(6)).toBe(false);
      vi.advanceTimersByTime(3_600_000);
      expect(budget.spend(101)).toBe(false);
      expect(budget.spend(100)).toBe(true);
    } finally {
      vi.useRealTimers();
    }
  });

  it('survives hibernation', () => {
    const saved = store();
    const before = new Budget(saved, 'b', rate);
    for (let i = 0; i < 99; i++) before.spend(1);
    expect(new Budget(saved, 'b', rate).spend(10)).toBe(false);
  });
});
