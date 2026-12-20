export default function steering(pi: {
  on(event: "agent_start" | "agent_end", listener: () => void): void;
  sendUserMessage(text: string, options: { deliverAs: "steer" }): void;
}): void;
