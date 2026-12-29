import { AddressGuard } from './guard';
import { RelayRoom } from './room';

export { AddressGuard, RelayRoom };

export interface Env {
  RELAY_ROOM: DurableObjectNamespace<RelayRoom>;
  ADDRESS_GUARD: DurableObjectNamespace<AddressGuard>;
  CONNECTIONS_PER_ADDRESS: RateLimit;
}

const ROUTE = /^\/v1\/hosts\/([0-9a-f]{64})\/(control|device|legs\/([0-9a-f]{32}))$/;

const BLOCK_MS = 10_000;
const MAX_REMEMBERED = 10_000;
/** Addresses over their limit, so refusing them again costs no further lookup. */
const blockedUntil = new Map<string, number>();

async function admit(address: string, env: Env): Promise<boolean> {
  if ((blockedUntil.get(address) ?? 0) > Date.now()) return false;
  // Approximate, but spares the exact count from the largest floods.
  const { success } = await env.CONNECTIONS_PER_ADDRESS.limit({ key: address });
  const guard = env.ADDRESS_GUARD.get(env.ADDRESS_GUARD.idFromName(address));
  try {
    if (success && (await guard.admit())) return true;
  } catch (error) {
    // Overloaded or restarting. Letting everyone in would defeat the limit.
    console.error('address guard failed', error);
  }
  if (blockedUntil.size >= MAX_REMEMBERED) blockedUntil.clear();
  blockedUntil.set(address, Date.now() + BLOCK_MS);
  return false;
}

/** One IPv6 customer controls at least a /64, so its addresses count as one. */
export function addressGroup(address: string): string {
  if (!address.includes(':')) return address;
  const [head, tail] = address.split('::');
  const start = head ? head.split(':') : [];
  const end = tail ? tail.split(':') : [];
  const zeros = tail === undefined ? 0 : 8 - start.length - end.length;
  const groups = [...start, ...Array<string>(Math.max(0, zeros)).fill('0'), ...end];
  return groups
    .slice(0, 4)
    .map((group) => parseInt(group, 16).toString(16))
    .join(':');
}

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const { pathname } = new URL(request.url);
    if (pathname === '/health') return new Response('ok');

    const match = ROUTE.exec(pathname);
    if (!match) return new Response('not found', { status: 404 });
    if (request.headers.get('Upgrade')?.toLowerCase() !== 'websocket') {
      return new Response('expected websocket', { status: 426 });
    }
    // Browsers always send Origin; native clients never do. No page may use the relay.
    if (request.headers.has('Origin')) return new Response('forbidden', { status: 403 });

    // Before waking the laptop's object.
    const address = request.headers.get('CF-Connecting-IP') ?? 'unknown';
    if (!(await admit(addressGroup(address), env))) {
      return new Response('too many connections', { status: 429, headers: { 'Retry-After': '10' } });
    }

    const hostId = match[1];
    return env.RELAY_ROOM.get(env.RELAY_ROOM.idFromName(hostId)).fetch(request);
  },
} satisfies ExportedHandler<Env>;
