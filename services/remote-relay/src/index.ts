import { RelayRoom } from './room';

export { RelayRoom };

export interface Env {
  RELAY_ROOM: DurableObjectNamespace<RelayRoom>;
}

const ROUTE = /^\/v1\/hosts\/([0-9a-f]{64})\/(control|device|legs\/([0-9a-f]{32}))$/;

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

    const hostId = match[1];
    return env.RELAY_ROOM.get(env.RELAY_ROOM.idFromName(hostId)).fetch(request);
  },
} satisfies ExportedHandler<Env>;
