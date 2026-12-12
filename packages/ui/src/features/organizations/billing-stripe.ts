import type { RequestLifetime } from "@/lib/request-lifetime";

type StripeAction = "setup" | "portal" | { period_start: number };

export async function openStripe(
  lifetime: RequestLifetime,
  endpoint: string,
  csrf: string,
  action: StripeAction,
  refresh: () => void,
) {
  const invoice = typeof action === "object";
  const path = invoice ? "invoices/payment" : action;
  const body = invoice
    ? action
    : action === "setup"
      ? { accepted_pilot_pricing: true }
      : undefined;
  const response = await lifetime.fetch(`${endpoint}/${path}`, {
    method: "POST",
    credentials: "same-origin",
    headers: { "Content-Type": "application/json", "X-CSRF-Token": csrf },
    body: JSON.stringify(body),
  });
  if ([401, 403, 404].includes(response.status)) return refresh();
  if (invoice && response.status === 409) return refresh();
  if (!response.ok) throw new Error("Stripe session unavailable");
  const result = (await lifetime.read(() => response.json())) as {
    url: string;
  };
  const destination = new URL(result.url);
  const host = invoice
    ? "invoice.stripe.com"
    : action === "setup"
      ? "checkout.stripe.com"
      : "billing.stripe.com";
  if (
    destination.origin !== `https://${host}` ||
    destination.username ||
    destination.password
  )
    throw new Error("Invalid Stripe session address");
  lifetime.check();
  window.location.assign(destination.href);
}
