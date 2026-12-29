import { DurableObject } from 'cloudflare:workers';
import { Budget } from './budget';
import type { Rate } from './budget';
import type { Env } from './index';

export const HANDSHAKE_TIMEOUT_MS = 10_000;
/** Signed-in sockets per laptop. */
export const MAX_SOCKETS = 24;
/** Sockets per laptop that have not signed in yet. */
export const MAX_PENDING = 16;
export const MAX_FRAME_BYTES = 64 * 1024 + 1;
export const MAX_CONTROL_CHARS = 16 * 1024;
export const MAX_DEVICES = 16;
export const MAX_TICKET_TTL_MS = 120_000;
export const MAX_UNACKED_BYTES = 2 * 1024 * 1024;
/** How long an absent laptop's data is kept. It sends its phones again on return. */
export const FORGET_AFTER_MS = 60 * 60 * 1000;

/** Per laptop, both directions and all phones together. */
export const MESSAGES: Rate = { burst: 20_000, perSecond: 50 };
export const BYTES: Rate = { burst: 64 * 1024 * 1024, perSecond: 128 * 1024 };
/** Messages from the laptop to the relay itself, each of which writes to storage. */
export const CONTROL_MESSAGES: Rate = { burst: 60, perSecond: 1 };

const FRAME_DATA = 0;
const FRAME_ACK = 1;

export const CLOSE = {
  protocol: 4000,
  replaced: 4001,
  unauthorized: 4003,
  hostOffline: 4004,
  timeout: 4008,
  peerClosed: 4010,
  revoked: 4011,
  tooSlow: 4013,
  busy: 4029,
} as const;

type Role = 'control' | 'device' | 'leg';
type Stage = 'auth' | 'control' | 'waiting' | 'spliced';

interface Attachment {
  role: Role;
  stage: Stage;
  hostId: string;
  conn: string;
  nonce: string;
  since: number;
  key?: string;
}

interface Ticket {
  hash: string;
  expiresAt: number;
}

const hex = (bytes: ArrayBuffer | Uint8Array): string =>
  [...new Uint8Array(bytes)].map((b) => b.toString(16).padStart(2, '0')).join('');

const unhex = (value: unknown, length: number): Uint8Array | null =>
  typeof value === 'string' && value.length === length * 2 && /^[0-9a-f]+$/.test(value)
    ? Uint8Array.from(value.match(/../g)!, (pair) => parseInt(pair, 16))
    : null;

const sha256Hex = async (bytes: Uint8Array): Promise<string> =>
  hex(await crypto.subtle.digest('SHA-256', bytes));

const randomHex = (length: number): string => hex(crypto.getRandomValues(new Uint8Array(length)));

export const authMessage = (a: { role: Role; hostId: string; conn: string; nonce: string }) =>
  new TextEncoder().encode(`goose-remote-relay-v1|${a.role}|${a.hostId}|${a.conn}|${a.nonce}`);

/**
 * One room per laptop. Joins a device socket to a host socket and copies opaque
 * frames between them. It never sees plaintext: the payload is an inner TLS
 * session between the two endpoints.
 */
export class RelayRoom extends DurableObject<Env> {
  // Bytes sent by each endpoint that its peer has not acknowledged. Losing this
  // on hibernation is safe: an object with frames in flight is not idle.
  private unacked = new Map<string, number>();
  private readonly messages: Budget;
  private readonly bytes: Budget;
  private readonly controlMessages: Budget;

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    this.messages = new Budget(ctx.storage.kv, 'budget:messages', MESSAGES);
    this.bytes = new Budget(ctx.storage.kv, 'budget:bytes', BYTES);
    this.controlMessages = new Budget(ctx.storage.kv, 'budget:control', CONTROL_MESSAGES);
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair('ping', 'pong'));
  }

  async fetch(request: Request): Promise<Response> {
    this.makeRoom();
    const [, , , hostId, kind, leg] = new URL(request.url).pathname.split('/');
    const role: Role = kind === 'legs' ? 'leg' : (kind as Role);
    const conn = role === 'leg' ? leg : randomHex(16);
    const attachment: Attachment = {
      role,
      stage: 'auth',
      hostId,
      conn,
      nonce: randomHex(32),
      since: Date.now(),
    };

    const { 0: client, 1: server } = new WebSocketPair();
    this.ctx.acceptWebSocket(server, [role, `conn:${conn}`]);
    server.serializeAttachment(attachment);
    server.send(JSON.stringify({ t: 'challenge', nonce: attachment.nonce, conn }));
    await this.arm();
    return new Response(null, { status: 101, webSocket: client });
  }

  async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    const attachment = ws.deserializeAttachment() as Attachment;
    if (attachment.stage === 'spliced') {
      this.forward(ws, attachment, message);
      return;
    }
    if (typeof message !== 'string' || message.length > MAX_CONTROL_CHARS) {
      this.drop(ws, CLOSE.protocol, 'unexpected frame');
      return;
    }

    let body: Record<string, unknown>;
    try {
      body = JSON.parse(message);
      if (typeof body !== 'object' || body === null) throw new Error('not an object');
    } catch {
      this.drop(ws, CLOSE.protocol, 'invalid json');
      return;
    }

    if (attachment.stage === 'auth') await this.authenticate(ws, attachment, body);
    else if (attachment.stage === 'control') await this.onControl(ws, body);
    else this.drop(ws, CLOSE.protocol, 'not ready');
  }

  async webSocketClose(ws: WebSocket): Promise<void> {
    this.closePeer(ws);
    await this.arm();
  }

  async webSocketError(ws: WebSocket): Promise<void> {
    this.closePeer(ws);
    await this.arm();
  }

  async alarm(): Promise<void> {
    const cutoff = Date.now() - HANDSHAKE_TIMEOUT_MS;
    for (const ws of this.ctx.getWebSockets()) {
      const { stage, since } = ws.deserializeAttachment() as Attachment;
      if ((stage === 'auth' || stage === 'waiting') && since <= cutoff) {
        this.drop(ws, CLOSE.timeout, 'timed out');
      }
    }
    const forgetAt = this.ctx.storage.kv.get<number>('forgetAt');
    if (forgetAt !== undefined && forgetAt <= Date.now() && !this.controlSocket()) {
      await this.ctx.storage.deleteAll();
    }
    await this.arm();
  }

  /** Sets the alarm for the next handshake timeout, or for forgetting an absent laptop. */
  private async arm(): Promise<void> {
    const due = this.open()
      .map(({ attachment }) => attachment)
      .filter(({ stage }) => stage === 'auth' || stage === 'waiting')
      .map(({ since }) => since + HANDSHAKE_TIMEOUT_MS);
    const { kv } = this.ctx.storage;
    if (this.controlSocket()) {
      kv.delete('forgetAt');
    } else if ([...kv.list({ limit: 1 })].length > 0) {
      const forgetAt = kv.get<number>('forgetAt') ?? Date.now() + FORGET_AFTER_MS;
      kv.put('forgetAt', forgetAt);
      due.push(forgetAt);
    }
    if (due.length > 0) await this.ctx.storage.setAlarm(Math.min(...due));
  }

  private open(): { ws: WebSocket; attachment: Attachment }[] {
    return this.ctx
      .getWebSockets()
      .filter((ws) => ws.readyState === WebSocket.OPEN)
      .map((ws) => ({ ws, attachment: ws.deserializeAttachment() as Attachment }));
  }

  /**
   * Drops the oldest sockets that haven't signed in when there are too many.
   * Refusing new ones instead would let a stranger lock the owner out, and
   * signing in takes the owner a fraction of a second.
   */
  private makeRoom(): void {
    const pending = this.open()
      .filter(({ attachment }) => attachment.stage === 'auth')
      .sort((a, b) => a.attachment.since - b.attachment.since);
    for (const { ws } of pending.slice(0, Math.max(0, pending.length - MAX_PENDING + 1))) {
      this.drop(ws, CLOSE.busy, 'too many connections');
    }
  }

  private async authenticate(
    ws: WebSocket,
    attachment: Attachment,
    body: Record<string, unknown>
  ): Promise<void> {
    const key = unhex(body.key, 32);
    const sig = unhex(body.sig, 64);
    if (!key || !sig || !(await this.verify(key, sig, attachment))) {
      this.drop(ws, CLOSE.unauthorized, 'unauthorized');
      return;
    }
    if (ws.readyState !== WebSocket.OPEN) return;
    const keyHex = hex(key);

    if (attachment.role === 'device') {
      await this.admitDevice(ws, { ...attachment, key: keyHex }, body.ticket);
      return;
    }
    if ((await sha256Hex(key)) !== attachment.hostId) {
      this.drop(ws, CLOSE.unauthorized, 'unauthorized');
      return;
    }
    if (attachment.role === 'control') {
      for (const other of this.ctx.getWebSockets('control')) {
        if (other !== ws && (other.deserializeAttachment() as Attachment).stage === 'control') {
          this.drop(other, CLOSE.replaced, 'replaced');
        }
      }
      ws.serializeAttachment({ ...attachment, stage: 'control', key: keyHex });
      ws.send(JSON.stringify({ t: 'ok' }));
      await this.arm();
      return;
    }
    this.splice(ws, { ...attachment, key: keyHex });
  }

  private async verify(key: Uint8Array, sig: Uint8Array, a: Attachment): Promise<boolean> {
    try {
      const imported = await crypto.subtle.importKey('raw', key, 'Ed25519', false, ['verify']);
      return await crypto.subtle.verify('Ed25519', imported, sig, authMessage(a));
    } catch {
      return false;
    }
  }

  private async admitDevice(ws: WebSocket, a: Attachment, ticket: unknown): Promise<void> {
    const devices = this.ctx.storage.kv.get<string[]>('devices');
    if (!devices) {
      this.drop(ws, CLOSE.hostOffline, 'host offline');
      return;
    }
    if (!devices.includes(a.key!) && !(await this.redeemTicket(ticket))) {
      this.drop(ws, CLOSE.unauthorized, 'unauthorized');
      return;
    }
    const control = this.controlSocket();
    if (!control) {
      this.drop(ws, CLOSE.hostOffline, 'host offline');
      return;
    }
    // The phone's socket and the laptop's matching one.
    const signedIn = this.open().filter(({ attachment }) => attachment.stage !== 'auth').length;
    if (signedIn + 2 > MAX_SOCKETS) {
      this.drop(ws, CLOSE.busy, 'too many connections');
      return;
    }
    if (!this.messages.hasReserve() || !this.bytes.hasReserve()) {
      this.drop(ws, CLOSE.busy, 'too much traffic');
      return;
    }
    ws.serializeAttachment({ ...a, stage: 'waiting', since: Date.now() });
    await this.arm();
    control.send(JSON.stringify({ t: 'open', conn: a.conn }));
  }

  private async redeemTicket(ticket: unknown): Promise<boolean> {
    const bytes = unhex(ticket, 32);
    if (!bytes) return false;
    const hash = await sha256Hex(bytes);
    return this.ctx.storage.transaction(async (txn) => {
      const stored = await txn.get<Ticket>('ticket');
      if (!stored || stored.hash !== hash) return false;
      await txn.delete('ticket');
      return stored.expiresAt > Date.now();
    });
  }

  private controlSocket(): WebSocket | undefined {
    return this.ctx
      .getWebSockets('control')
      .find(
        (ws) =>
          ws.readyState === WebSocket.OPEN &&
          (ws.deserializeAttachment() as Attachment).stage === 'control'
      );
  }

  private splice(leg: WebSocket, a: Attachment): void {
    const device = this.ctx.getWebSockets(`conn:${a.conn}`).find((ws) => {
      const other = ws.deserializeAttachment() as Attachment;
      return other.role === 'device' && other.stage === 'waiting';
    });
    if (!device) {
      this.drop(leg, CLOSE.peerClosed, 'no such connection');
      return;
    }
    const deviceAttachment = device.deserializeAttachment() as Attachment;
    device.serializeAttachment({ ...deviceAttachment, stage: 'spliced' });
    leg.serializeAttachment({ ...a, stage: 'spliced' });
    const ready = JSON.stringify({ t: 'ready' });
    device.send(ready);
    leg.send(ready);
  }

  private async onControl(ws: WebSocket, body: Record<string, unknown>): Promise<void> {
    if (!this.controlMessages.spend(1)) {
      this.drop(ws, CLOSE.busy, 'too many messages');
      return;
    }
    if (body.t === 'devices' && Array.isArray(body.keys) && body.keys.length <= MAX_DEVICES) {
      const keys = body.keys;
      if (!keys.every((key): key is string => unhex(key, 32) !== null)) {
        this.drop(ws, CLOSE.protocol, 'invalid device key');
        return;
      }
      const previous = (await this.ctx.storage.get<string[]>('devices')) ?? [];
      await this.ctx.storage.put('devices', keys);
      const removed = new Set(previous.filter((key) => !keys.includes(key)));
      for (const device of this.ctx.getWebSockets('device')) {
        const { key } = device.deserializeAttachment() as Attachment;
        if (key && removed.has(key)) this.dropPair(device, CLOSE.revoked, 'revoked');
      }
      ws.send(JSON.stringify({ t: 'devices_ok' }));
      return;
    }
    if (body.t === 'ticket' && unhex(body.hash, 32) && typeof body.ttlMs === 'number') {
      const ttl = Math.min(Math.max(body.ttlMs, 0), MAX_TICKET_TTL_MS);
      const ticket: Ticket = { hash: body.hash as string, expiresAt: Date.now() + ttl };
      await this.ctx.storage.put('ticket', ticket);
      ws.send(JSON.stringify({ t: 'ticket_ok' }));
      return;
    }
    this.drop(ws, CLOSE.protocol, 'unknown control message');
  }

  private forward(ws: WebSocket, a: Attachment, message: string | ArrayBuffer): void {
    if (typeof message === 'string' || message.byteLength > MAX_FRAME_BYTES) {
      this.dropPair(ws, CLOSE.protocol, 'unexpected frame');
      return;
    }
    const peer = this.peerOf(ws, a);
    if (!peer) {
      this.drop(ws, CLOSE.peerClosed, 'peer closed');
      return;
    }

    if (!this.messages.spend(1) || !this.bytes.spend(message.byteLength)) {
      this.dropPair(ws, CLOSE.busy, 'too much traffic');
      return;
    }

    const kind = message.byteLength > 0 ? new DataView(message).getUint8(0) : -1;
    if (kind === FRAME_DATA) {
      const slot = `${a.conn}:${a.role}`;
      const total = (this.unacked.get(slot) ?? 0) + message.byteLength - 1;
      if (total > MAX_UNACKED_BYTES) {
        this.dropPair(ws, CLOSE.tooSlow, 'peer too slow');
        return;
      }
      this.unacked.set(slot, total);
    } else if (kind === FRAME_ACK && message.byteLength === 5) {
      const slot = `${a.conn}:${a.role === 'leg' ? 'device' : 'leg'}`;
      const acked = new DataView(message).getUint32(1);
      this.unacked.set(slot, Math.max(0, (this.unacked.get(slot) ?? 0) - acked));
    } else {
      this.dropPair(ws, CLOSE.protocol, 'unknown frame');
      return;
    }
    peer.send(message);
  }

  private peerOf(_ws: WebSocket, a: Attachment): WebSocket | undefined {
    return this.ctx.getWebSockets(`conn:${a.conn}`).find((other) => {
      const o = other.deserializeAttachment() as Attachment;
      return o.role !== a.role && o.stage === 'spliced' && other.readyState === WebSocket.OPEN;
    });
  }

  private closePeer(ws: WebSocket): void {
    const a = ws.deserializeAttachment() as Attachment;
    if (a.stage !== 'spliced') return;
    this.unacked.delete(`${a.conn}:leg`);
    this.unacked.delete(`${a.conn}:device`);
    const peer = this.peerOf(ws, a);
    if (peer) this.drop(peer, CLOSE.peerClosed, 'peer closed');
  }

  private dropPair(ws: WebSocket, code: number, reason: string): void {
    const peer = this.peerOf(ws, ws.deserializeAttachment() as Attachment);
    this.drop(ws, code, reason);
    if (peer) this.drop(peer, code, reason);
  }

  private drop(ws: WebSocket, code: number, reason: string): void {
    try {
      ws.close(code, reason);
    } catch {
      // Already closed.
    }
  }
}
