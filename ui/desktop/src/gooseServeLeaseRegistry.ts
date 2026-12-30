import type { GooseServeExitSignal, GooseServeResult, Logger } from './gooseServe';

export const GOOSE_SERVE_EXITED_USER_MESSAGE =
  "This window's Goose backend stopped. Close this window and open a new chat to start a new backend. If this keeps happening, restart Goose Desktop.";

export interface AcpConnectionInfo {
  readonly acpUrl: string;
  readonly isManagedBackend: boolean;
}

/** Keeps goose running for something that isn't a window. */
export interface GooseServeHold {
  readonly lease: GooseServeLease;
  release: () => Promise<void>;
}

export interface GooseServeLease extends AcpConnectionInfo {
  secretKey: string;
  certFingerprint: string | null;
  cleanup: () => Promise<void>;
  windowIds: Set<number>;
  holds: Set<GooseServeHold>;
  cleanedUp: boolean;
  exited: boolean;
  exitCode: number | null;
  exitSignal: GooseServeExitSignal;
}

export class GooseServeLeaseRegistry {
  private leasesByWindowId = new Map<number, GooseServeLease>();
  private heldLeases = new Set<GooseServeLease>();
  private shared: Promise<GooseServeLease> | null = null;

  constructor(private readonly logger: Logger) {}

  create(result: GooseServeResult, secretKey: string): GooseServeLease {
    const lease: GooseServeLease = {
      acpUrl: result.acpUrl,
      isManagedBackend: true,
      secretKey,
      certFingerprint: result.certFingerprint,
      cleanup: result.cleanup,
      windowIds: new Set<number>(),
      holds: new Set(),
      cleanedUp: false,
      exited: false,
      exitCode: null,
      exitSignal: null,
    };

    const markExited = ({
      code,
      signal,
      logUnexpected,
    }: {
      code?: number | null;
      signal?: GooseServeExitSignal;
      logUnexpected: boolean;
    }) => {
      const firstExit = !lease.exited;
      lease.exited = true;
      if (code !== undefined) {
        lease.exitCode = code;
      }
      if (signal !== undefined) {
        lease.exitSignal = signal;
      }

      if (logUnexpected && firstExit && !lease.cleanedUp) {
        this.logger.error('Goose ACP server exited unexpectedly', {
          code: lease.exitCode,
          signal: lease.exitSignal,
          windowIds: [...lease.windowIds],
        });
      }
    };

    result.process.once('exit', (code, signal) => {
      markExited({ code, signal, logUnexpected: true });
    });

    if (result.hasExited()) {
      const exitDetails = result.getExitDetails();
      markExited({ code: exitDetails.code, signal: exitDetails.signal, logUnexpected: false });
    }

    return lease;
  }

  createExternal(
    acpUrl: string,
    secretKey: string,
    cleanup: () => Promise<void> = async () => undefined
  ): GooseServeLease {
    return {
      acpUrl,
      isManagedBackend: false,
      secretKey,
      certFingerprint: null,
      cleanup,
      windowIds: new Set<number>(),
      holds: new Set(),
      cleanedUp: false,
      exited: false,
      exitCode: null,
      exitSignal: null,
    };
  }

  /**
   * Holds the one goose that every window and paired phone uses, so they all show the same
   * chats. Starts it unless it is running already.
   */
  async holdShared(start: () => Promise<GooseServeLease>): Promise<GooseServeHold> {
    for (;;) {
      const starting = (this.shared ??= start());
      let lease: GooseServeLease;
      try {
        lease = await starting;
      } catch (error) {
        if (this.shared === starting) {
          this.shared = null;
        }
        throw error;
      }
      if (!lease.exited && !lease.cleanedUp) {
        return this.hold(lease);
      }
      if (this.shared === starting) {
        this.shared = null;
      }
    }
  }

  hold(lease: GooseServeLease): GooseServeHold {
    const hold: GooseServeHold = {
      lease,
      release: async () => {
        if (lease.holds.delete(hold)) {
          await this.cleanupUnused(lease);
        }
      },
    };
    lease.holds.add(hold);
    this.heldLeases.add(lease);
    return hold;
  }

  get(windowId: number): GooseServeLease | null {
    return this.leasesByWindowId.get(windowId) ?? null;
  }

  getAcpUrl(windowId: number): string | null {
    return this.getAcpConnectionInfo(windowId)?.acpUrl ?? null;
  }

  getAcpConnectionInfo(windowId: number): AcpConnectionInfo | null {
    const lease = this.get(windowId);
    if (!lease) {
      return null;
    }
    if (lease.exited) {
      throw new Error(GOOSE_SERVE_EXITED_USER_MESSAGE);
    }
    return { acpUrl: lease.acpUrl, isManagedBackend: lease.isManagedBackend };
  }

  getSecretKey(windowId: number): string | null {
    const lease = this.get(windowId);
    if (!lease) {
      return null;
    }
    if (lease.exited) {
      throw new Error(GOOSE_SERVE_EXITED_USER_MESSAGE);
    }
    return lease.secretKey;
  }

  attachWindow(windowId: number, lease: GooseServeLease) {
    lease.windowIds.add(windowId);
    this.leasesByWindowId.set(windowId, lease);
  }

  async releaseWindow(windowId: number) {
    const lease = this.leasesByWindowId.get(windowId);
    this.leasesByWindowId.delete(windowId);

    if (!lease) {
      return;
    }

    lease.windowIds.delete(windowId);
    await this.cleanupUnused(lease);
  }

  private async cleanupUnused(lease: GooseServeLease) {
    if (lease.holds.size === 0) {
      this.heldLeases.delete(lease);
      if (lease.windowIds.size === 0) {
        await this.cleanupLease(lease);
      }
    }
  }

  async cleanupLease(lease: GooseServeLease) {
    if (lease.cleanedUp) {
      return;
    }

    lease.cleanedUp = true;
    for (const windowId of lease.windowIds) {
      this.leasesByWindowId.delete(windowId);
    }
    lease.windowIds.clear();
    lease.holds.clear();
    this.heldLeases.delete(lease);

    try {
      await lease.cleanup();
    } catch (error) {
      this.logger.error('Failed to cleanup goose serve backend:', error);
    }
  }

  activeLeaseCount(): number {
    return this.uniqueLeases().length;
  }

  async cleanupAll() {
    await Promise.all(this.uniqueLeases().map((lease) => this.cleanupLease(lease)));
  }

  private uniqueLeases(): GooseServeLease[] {
    return [...new Set([...this.leasesByWindowId.values(), ...this.heldLeases])];
  }
}
