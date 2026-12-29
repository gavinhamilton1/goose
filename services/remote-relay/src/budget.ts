export interface Rate {
  burst: number;
  perSecond: number;
}

interface Saved {
  left: number;
  at: number;
}

/**
 * An allowance that refills over time. It is saved after every twentieth of the
 * burst, so letting the object hibernate doesn't bring back a full one.
 */
export class Budget {
  private left: number;
  private at: number;
  private unsaved = 0;

  constructor(
    private readonly store: SyncKvStorage,
    private readonly name: string,
    private readonly rate: Rate
  ) {
    const saved = store.get<Saved>(name);
    this.left = saved?.left ?? rate.burst;
    this.at = saved?.at ?? Date.now();
  }

  /** Takes the amount if there is enough left. */
  spend(amount: number): boolean {
    const enough = this.available() >= amount;
    if (enough) {
      this.left -= amount;
      this.unsaved += amount;
    }
    if (this.unsaved >= this.rate.burst / 20) {
      this.store.put<Saved>(this.name, { left: this.left, at: this.at });
      this.unsaved = 0;
    }
    return enough;
  }

  /** Whether there is enough to be worth starting something new. */
  hasReserve(): boolean {
    return this.available() >= this.rate.burst / 20;
  }

  isFull(): boolean {
    return this.available() >= this.rate.burst;
  }

  private available(): number {
    const now = Date.now();
    const refill = (Math.max(0, now - this.at) / 1000) * this.rate.perSecond;
    this.left = Math.min(this.rate.burst, this.left + refill);
    this.at = now;
    return this.left;
  }
}
