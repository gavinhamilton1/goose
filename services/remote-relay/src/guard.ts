import { DurableObject } from 'cloudflare:workers';
import { Budget } from './budget';
import type { Rate } from './budget';
import type { Env } from './index';

export const CONNECTIONS: Rate = { burst: 120, perSecond: 2 };
const REFILLED_AFTER_MS = (CONNECTIONS.burst / CONNECTIONS.perSecond) * 1000;

/**
 * One per address. Counts exactly, which Cloudflare's rate limiter doesn't: it
 * let through 700 connections in 30 seconds when set to 240 a minute.
 */
export class AddressGuard extends DurableObject<Env> {
  private readonly connections = new Budget(this.ctx.storage.kv, 'connections', CONNECTIONS);

  async admit(): Promise<boolean> {
    if ((await this.ctx.storage.getAlarm()) === null) {
      await this.ctx.storage.setAlarm(Date.now() + REFILLED_AFTER_MS);
    }
    return this.connections.spend(1);
  }

  /** Keeps nothing about addresses that have gone quiet. */
  async alarm(): Promise<void> {
    if (this.connections.isFull()) await this.ctx.storage.deleteAll();
    else await this.ctx.storage.setAlarm(Date.now() + REFILLED_AFTER_MS);
  }
}
