export interface Delivery {
  id: string;
  queuedAt: number;
  receivedAt?: number;
}

// Shared by renderer-owned tasks and daemon tasks. Only receipts cross
// the parent API. A receipt proves retrieval, never that an agent acted.
export class DeliveryQueue {
  private pending: { text: string; receipt: Delivery }[] = [];
  readonly status = { deliveries: [] as Delivery[], queued: 0, received: 0 };

  send(text: string) {
    if (typeof text !== "string" || !text.trim() || text.length > 4096) throw new Error("Invalid message");
    if (this.pending.length >= 32) throw new Error("Recipient inbox full");
    const receipt = { id: crypto.randomUUID(), queuedAt: Date.now() };
    this.status.deliveries.push(receipt);
    if (this.status.deliveries.length > 32) this.status.deliveries.shift();
    this.status.queued++;
    this.pending.push({ text, receipt });
    return receipt;
  }

  receive() {
    this.status.received += this.pending.length;
    this.status.queued = 0;
    return this.pending.splice(0).map(({ text, receipt }) => {
      receipt.receivedAt = Date.now();
      return { from: "parent", text };
    });
  }
}
