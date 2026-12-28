import { env, runDurableObjectAlarm, runInDurableObject } from 'cloudflare:test';
import { describe, expect, it, vi } from 'vitest';
import worker from '../src/index';
import type { Env } from '../src/index';
import { CLOSE, HANDSHAKE_TIMEOUT_MS, MAX_FRAME_BYTES, MAX_SOCKETS } from '../src/room';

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

const call = (path: string, headers: Record<string, string> = { Upgrade: 'websocket' }) =>
  worker.fetch(new Request(`https://relay.test${path}`, { headers }), testEnv);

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
    const room = testEnv.RELAY_ROOM.get(testEnv.RELAY_ROOM.idFromName(hostId));
    await runInDurableObject(room, (_, state) => {
      for (const ws of state.getWebSockets()) {
        const a = ws.deserializeAttachment();
        ws.serializeAttachment({ ...a, since: a.since - HANDSHAKE_TIMEOUT_MS });
      }
    });
    await runDurableObjectAlarm(room);
    expect(await idle.next()).toEqual({ closed: CLOSE.timeout });
  });

  it('caps sockets per laptop', async () => {
    const { hostId } = await keys();
    for (let i = 0; i < MAX_SOCKETS; i++) await open(`/v1/hosts/${hostId}/control`);
    expect((await call(`/v1/hosts/${hostId}/control`)).status).toBe(429);
  });
});
