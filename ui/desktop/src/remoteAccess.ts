import type { ChildProcessWithoutNullStreams } from 'node:child_process';
import { createInterface } from 'node:readline';
import type { Logger } from './gooseServe';
import {
  isRemoteAccessOn,
  type RemoteAccessConfig,
  type RemoteAccessState,
  type RemotePhone,
} from './types/remoteAccess';

// `goose remote` gives its tasks 10 seconds to stop.
const STOP_TIMEOUT_MS = 15_000;

export interface PairingApproval {
  label: string;
  number: string;
}

interface RemoteAccessOptions {
  config: RemoteAccessConfig;
  launch: (config: RemoteAccessConfig) => Promise<ChildProcessWithoutNullStreams>;
  /** Asks the owner. Must settle, with any value, once `signal` aborts. */
  approve: (request: PairingApproval, signal: globalThis.AbortSignal) => Promise<boolean>;
  onChange: (state: RemoteAccessState) => void;
  logger: Logger;
}

type Event =
  | { type: 'relay'; online: boolean }
  | { type: 'phones'; phones: RemotePhone[] }
  | {
      type: 'pairing_code';
      attempt: number;
      code: string;
      picture: string;
      lifetimeSeconds: number;
    }
  | { type: 'pairing_failed'; attempt: number; message: string }
  | { type: 'approval'; id: number; label: string; number: string }
  | { type: 'approval_ended'; id: number }
  | { type: 'failed'; message: string };

/** Runs `goose remote`, which shares goose with paired phones, and tracks what it reports. */
export class RemoteAccess {
  private current: RemoteAccessState;
  private child: ChildProcessWithoutNullStreams | null = null;
  private stopped: Promise<void> = Promise.resolve();
  private attempt = 0;
  private approval: { id: number; closed: globalThis.AbortController } | null = null;

  constructor(private readonly options: RemoteAccessOptions) {
    this.current = {
      ...options.config,
      status: 'off',
      error: null,
      phones: [],
      pairing: null,
    };
  }

  get state(): RemoteAccessState {
    return this.current;
  }

  configure(config: RemoteAccessConfig): void {
    if (this.current.status !== 'off' && this.current.status !== 'failed') {
      throw new Error('Turn remote access off before changing it');
    }
    this.update({ relay: config.relay, folder: config.folder });
  }

  async start(): Promise<void> {
    if (isRemoteAccessOn(this.current.status) || this.current.status === 'stopping') {
      return;
    }
    this.update({ status: 'starting', error: null });
    let child: ChildProcessWithoutNullStreams;
    try {
      const { relay, folder } = this.current;
      child = await this.options.launch({ relay, folder });
    } catch (error) {
      if (this.turningOff()) {
        this.end('off', null);
      } else {
        this.end('failed', error instanceof Error ? error.message : String(error));
      }
      return;
    }
    this.watch(child);
    if (this.turningOff()) {
      this.hangUp(child);
    }
  }

  async stop(): Promise<void> {
    if (isRemoteAccessOn(this.current.status)) {
      this.closeApproval();
      this.update({ status: 'stopping', phones: [], pairing: null });
      const child = this.child;
      if (child) {
        this.hangUp(child);
      }
    }
    await this.stopped;
  }

  pair(): void {
    if (this.current.status !== 'online') {
      return;
    }
    this.closeApproval();
    this.update({ pairing: { step: 'preparing' } });
    this.attempt += 1;
    this.send({ type: 'pair', attempt: this.attempt });
  }

  cancelPairing(): void {
    this.closeApproval();
    this.update({ pairing: null });
    this.send({ type: 'cancel_pairing' });
  }

  revoke(id: string): void {
    if (this.current.phones.some((phone) => phone.id === id)) {
      this.send({ type: 'revoke', id });
    }
  }

  private turningOff(): boolean {
    return this.current.status === 'stopping';
  }

  private hangUp(child: ChildProcessWithoutNullStreams): void {
    child.stdin.end();
    const timer = setTimeout(() => child.kill('SIGKILL'), STOP_TIMEOUT_MS);
    child.once('close', () => clearTimeout(timer));
  }

  private send(command: object): void {
    if (this.child?.stdin.writable) {
      this.child.stdin.write(`${JSON.stringify(command)}\n`);
    }
  }

  private update(change: Partial<RemoteAccessState>): void {
    this.current = { ...this.current, ...change };
    this.options.onChange(this.current);
  }

  private end(status: 'off' | 'failed', error: string | null): void {
    this.closeApproval();
    this.child = null;
    this.update({ status, error, phones: [], pairing: null });
  }

  private watch(child: ChildProcessWithoutNullStreams): void {
    this.child = child;
    let failure: string | null = null;
    let complaint = '';
    createInterface({ input: child.stdout }).on('line', (line) => {
      let event: Event;
      try {
        event = JSON.parse(line) as Event;
      } catch {
        return;
      }
      if (event.type === 'failed') {
        failure = event.message;
      } else if (isRemoteAccessOn(this.current.status)) {
        this.handle(event);
      }
    });
    child.stderr.on('data', (data) => {
      complaint = `${complaint}${data}`.slice(-500);
    });
    // Writing just as it exits; 'close' reports that.
    child.stdin.on('error', () => {});
    this.stopped = new Promise((resolve) => {
      let ended = false;
      const finish = (reason: string) => {
        if (ended) {
          return;
        }
        ended = true;
        const wanted = this.turningOff();
        if (!wanted) {
          this.options.logger.error(`Remote access stopped: ${failure ?? reason}`);
        }
        this.end(wanted ? 'off' : 'failed', wanted ? null : (failure ?? reason));
        resolve();
      };
      child.once('error', (error) => finish(error.message));
      child.once('close', () => finish(complaint.trim() || 'goose stopped unexpectedly'));
    });
  }

  private handle(event: Exclude<Event, { type: 'failed' }>): void {
    switch (event.type) {
      case 'relay':
        this.update({ status: event.online ? 'online' : 'offline' });
        break;
      case 'phones':
        this.update({ phones: event.phones });
        break;
      case 'pairing_code':
        if (this.current.pairing?.step === 'preparing' && event.attempt === this.attempt) {
          this.update({
            pairing: {
              step: 'ready',
              code: event.code,
              picture: event.picture,
              expiresAt: Date.now() + event.lifetimeSeconds * 1000,
            },
          });
        }
        break;
      case 'pairing_failed':
        if (this.current.pairing?.step === 'preparing' && event.attempt === this.attempt) {
          this.update({ pairing: { step: 'failed', message: event.message } });
        }
        break;
      case 'approval':
        void this.ask(event.id, { label: event.label, number: event.number });
        break;
      case 'approval_ended':
        if (this.approval?.id === event.id) {
          this.closeApproval();
          this.update({ pairing: null });
        }
        break;
    }
  }

  private async ask(id: number, request: PairingApproval): Promise<void> {
    this.closeApproval();
    if (!this.current.pairing) {
      this.send({ type: 'answer', id, allow: false });
      return;
    }
    const closed = new globalThis.AbortController();
    this.approval = { id, closed };
    this.update({ pairing: { step: 'approving', label: request.label } });
    let allow = false;
    try {
      allow = (await this.options.approve(request, closed.signal)) && !closed.signal.aborted;
    } catch (error) {
      this.options.logger.error('Could not ask about a phone:', error);
    }
    this.send({ type: 'answer', id, allow });
  }

  private closeApproval(): void {
    this.approval?.closed.abort();
    this.approval = null;
  }
}
