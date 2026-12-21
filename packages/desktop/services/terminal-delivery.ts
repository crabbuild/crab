export const deliveryFailures = {
  receive: "Inbox check failed. Inspect the last receipt before resuming.",
  send: "Report delivery failed. Check the final answer before requesting another report.",
  ask: "Question failed. Resume to clarify what was needed.",
  ack: "Acknowledgement failed. Check the answer before resuming.",
  mailbox: "Mailbox unavailable. Inspect the last receipt before resuming.",
  full: "Parent inbox full. Read pending reports before resuming.",
  interrupted: "Exited before retrieving a message. Review it before resending.",
  unanswered: "Exited with an open question. Resume with clarification.",
  unacknowledged: "Answer not acknowledged. Check delivery before resuming.",
};

export type DeliveryFailure = keyof typeof deliveryFailures;
export function deliveryFailure(value: unknown): DeliveryFailure | undefined {
  return typeof value === "string" && Object.hasOwn(deliveryFailures, value) ? value as DeliveryFailure : undefined;
}

export interface Delivery {
  acknowledgedAt?: number;
  id: string;
  queuedAt: number;
  receivedAt?: number;
  questionId?: string;
}

export interface Question {
  id: string;
  text: string;
  askedAt: number;
  answeredAt?: number;
  receivedAt?: number;
  acknowledgedAt?: number;
}

// Questions are visible to the parent. Ordinary message bodies stay in
// the inbox. A receipt proves retrieval, never that an agent acted.
export class DeliveryQueue {
  private pending: { text: string; receipt: Delivery }[] = [];
  readonly status: { deliveries: Delivery[]; queued: number; received: number; contextReads?: string[]; question?: Question } =
    { deliveries: [], queued: 0, received: 0 };

  ask(text: string) {
    if (!text.trim() || text.length > 4096 || /[\p{Cc}\p{Bidi_Control}]/u.test(text)) throw new Error("Invalid question");
    if (this.status.question && !this.status.question.acknowledgedAt) throw new Error("Finish the current question first");
    this.status.question = { id: crypto.randomUUID(), text, askedAt: Date.now() };
    return this.status.question;
  }

  ack(id: string) {
    // Acknowledgement is an agent assertion, separate from retrieval.
    // The composer matches only random tokens issued to this particular run.
    if (/^context-[0-9a-f-]{36}$/.test(id)) {
      this.status.contextReads = [...new Set([...(this.status.contextReads ?? []), id])].slice(-32);
      return { contextId: id };
    }
    const q = this.status.question;
    if (!q || q.id !== id || !q.receivedAt) throw new Error("Retrieve this answer before acknowledging it");
    q.acknowledgedAt ??= Date.now();
    const receipt = this.status.deliveries.find(entry => entry.questionId === id);
    if (receipt) receipt.acknowledgedAt = q.acknowledgedAt;
    return { questionId: id, acknowledgedAt: q.acknowledgedAt };
  }

  send(text: string, questionId?: string) {
    if (typeof text !== "string" || !text.trim() || text.length > 4096) throw new Error("Invalid message");
    if (this.pending.length >= 32) throw new Error("Recipient inbox full");
    const receipt: Delivery = { id: crypto.randomUUID(), queuedAt: Date.now() };
    if (questionId !== undefined) {
      const q = this.status.question;
      if (!q || q.id !== questionId || q.answeredAt) throw new Error("Question expired or already answered");
      q.answeredAt = receipt.queuedAt;
      receipt.questionId = questionId;
    }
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
      if (receipt.questionId && this.status.question) {
        this.status.question.receivedAt = receipt.receivedAt;
        return { from: "parent", text, questionId: receipt.questionId };
      }
      return { from: "parent", text };
    });
  }
}
