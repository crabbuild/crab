import { useState } from "react";
import { ArrowRightIcon, InfoIcon } from "@primer/octicons-react";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import {
  Field,
  FieldError,
  FieldGroup,
  FieldLabel,
} from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { useRequest } from "@/lib/api";
import type {
  BillingCurrentUsage,
  BillingOverview,
  BillingRepositoryUsagePage,
} from "@/lib/contracts";
import { isStaleRequest, useRequestLifetime } from "@/lib/request-lifetime";

type Plan = {
  baseCents: number;
  includedStorage: number;
  includedDownloads: number;
  storageCents: number;
  downloadCents: number;
};

const preview: Plan = {
  baseCents: 3900,
  includedStorage: 250,
  includedDownloads: 250,
  storageCents: 5,
  downloadCents: 8,
};

const usd = new Intl.NumberFormat("en-US", {
  style: "currency",
  currency: "USD",
});
const money = (cents: number) => usd.format(cents / 100);
const utcDate = new Intl.DateTimeFormat(undefined, {
  dateStyle: "medium",
  timeZone: "UTC",
});
const date = (seconds: number) => utcDate.format(seconds * 1000);
const utcDateTime = new Intl.DateTimeFormat(undefined, {
  dateStyle: "medium",
  timeStyle: "short",
  timeZone: "UTC",
});
const dateTime = (seconds: number) => utcDateTime.format(seconds * 1000);

export function OrganizationBilling({
  endpoint,
  csrf,
  plan,
  planHref,
}: {
  endpoint: string;
  csrf: string;
  plan?: boolean;
  planHref?: string;
}) {
  const billing = useRequest<BillingOverview>(endpoint, undefined, undefined, {
    interval: (data) => {
      if (data.status === "setup_pending") return 5_000;
      return data.status === "active" ||
        data.status === "metering_pending" ||
        data.status === "export" ||
        data.collection_paused
        ? 30_000
        : null;
    },
  });
  return (
    <Result state={billing} timingLabel="Billing">
      {(data) =>
        plan ? (
          <OrganizationBillingPlan data={data} />
        ) : data.status === "disabled" ? (
          <BillingDisabled planHref={planHref} />
        ) : (
          <HostedBilling
            data={data}
            endpoint={endpoint}
            csrf={csrf}
            planHref={planHref}
            refresh={billing.retry}
          />
        )
      }
    </Result>
  );
}

function BillingDisabled({ planHref }: { planHref?: string }) {
  return (
    <>
      <h2 className="m-0 font-semibold tracking-tight">Billing overview</h2>
      <Alert role="status">
        <InfoIcon aria-hidden="true" />
        <AlertTitle>Managed billing is unavailable on this server</AlertTitle>
        <AlertDescription>
          Actual usage, payment details, and invoices appear here once managed
          billing is enabled for this organization.
        </AlertDescription>
      </Alert>
      <Card>
        <CardHeader>
          <CardTitle>Hosted Team plan</CardTitle>
          <CardDescription>
            Preview the proposed rates for fully managed hosting, storage, and
            downloads.
          </CardDescription>
        </CardHeader>
        <CardContent>
          <Button variant="outline" asChild>
            <Link href={planHref}>
              View plan preview
              <ArrowRightIcon data-icon="inline-end" aria-hidden="true" />
            </Link>
          </Button>
        </CardContent>
      </Card>
    </>
  );
}

const statuses: Record<BillingOverview["status"], string> = {
  disabled: "Unavailable",
  available: "Payment setup available",
  setup_pending: "Payment setup pending",
  metering_pending: "Payment method saved. Usage qualification pending.",
  active: "Active",
  export: "Read-only export",
  canceled: "Canceled",
};

function HostedBilling({
  data,
  endpoint,
  csrf,
  planHref,
  refresh,
}: {
  data: BillingOverview;
  endpoint: string;
  csrf: string;
  planHref?: string;
  refresh: () => void;
}) {
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");
  const [showCancellation, setShowCancellation] = useState(false);
  const capture = useRequestLifetime({ scope: endpoint, route: true });
  async function openStripe(action: "setup" | "portal") {
    const lifetime = capture();
    setPending(true);
    setError("");
    try {
      const response = await lifetime.fetch(`${endpoint}/${action}`, {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json", "X-CSRF-Token": csrf },
        body:
          action === "setup"
            ? JSON.stringify({ accepted_pilot_pricing: true })
            : undefined,
      });
      if (!response.ok) throw new Error("Stripe session unavailable");
      const result = (await lifetime.read(() => response.json())) as {
        url: string;
      };
      const destination = new URL(result.url);
      const host =
        action === "setup" ? "checkout.stripe.com" : "billing.stripe.com";
      if (
        destination.origin !== `https://${host}` ||
        destination.username ||
        destination.password
      )
        throw new Error("Invalid Stripe session address");
      lifetime.check();
      window.location.assign(destination.href);
    } catch (failure) {
      if (!isStaleRequest(failure))
        setError("Could not open Stripe. Try again.");
    } finally {
      if (lifetime.current()) setPending(false);
    }
  }

  async function scheduleCancellation() {
    const lifetime = capture();
    setPending(true);
    setError("");
    try {
      const response = await lifetime.fetch(`${endpoint}/cancel`, {
        method: "POST",
        credentials: "same-origin",
        headers: { "X-CSRF-Token": csrf },
      });
      if (!response.ok) throw new Error("Could not schedule cancellation");
      lifetime.check();
      setShowCancellation(false);
      refresh();
    } catch (failure) {
      if (!isStaleRequest(failure))
        setError("Could not schedule cancellation. Try again.");
    } finally {
      if (lifetime.current()) setPending(false);
    }
  }

  return (
    <>
      <h2 className="m-0 font-semibold tracking-tight">Billing overview</h2>
      {data.collection_paused && (
        <Alert>
          <InfoIcon aria-hidden="true" />
          <AlertTitle>New invoices are on hold</AlertTitle>
          <AlertDescription>
            Crab continues recording usage. Issued invoices follow their
            existing payment schedule.
          </AlertDescription>
        </Alert>
      )}
      <Card>
        <CardHeader>
          <CardTitle>Crab Team</CardTitle>
          <CardDescription>{statuses[data.status]}</CardDescription>
        </CardHeader>
        <CardContent className="grid gap-3">
          <div className="flex flex-wrap items-center gap-2">
            <Button variant="outline" asChild>
              <Link href={planHref}>View plan</Link>
            </Button>
            {data.can_set_up && (
              <Button
                disabled={pending}
                onClick={() => void openStripe("setup")}
              >
                Set up Stripe test billing
              </Button>
            )}
            {data.can_manage_payment && (
              <Button
                disabled={pending}
                onClick={() => void openStripe("portal")}
              >
                Manage payment details
              </Button>
            )}
            {data.status === "active" &&
              data.cancellation_at === null &&
              data.plan && (
                <Dialog
                  open={showCancellation}
                  onOpenChange={(open) => {
                    if (!pending) {
                      setError("");
                      setShowCancellation(open);
                    }
                  }}
                >
                  <DialogTrigger asChild>
                    <Button variant="ghost" disabled={pending}>
                      Schedule cancellation
                    </Button>
                  </DialogTrigger>
                  <DialogContent>
                    <DialogHeader>
                      <DialogTitle>Schedule cancellation</DialogTitle>
                      <DialogDescription>
                        Billing ends after the current UTC billing period. Your
                        organization then has {data.plan.export_days} days of
                        read-only access to export its repositories. Export
                        downloads are free.
                      </DialogDescription>
                    </DialogHeader>
                    {error && (
                      <p role="alert" className="m-0 text-destructive">
                        {error}
                      </p>
                    )}
                    <DialogFooter>
                      <Button
                        variant="outline"
                        disabled={pending}
                        onClick={() => setShowCancellation(false)}
                      >
                        Keep plan
                      </Button>
                      <Button
                        variant="destructive"
                        disabled={pending}
                        onClick={() => void scheduleCancellation()}
                      >
                        {pending ? "Scheduling…" : "Confirm cancellation"}
                      </Button>
                    </DialogFooter>
                  </DialogContent>
                </Dialog>
              )}
          </div>
          {data.can_set_up && (
            <p className="m-0 text-sm text-muted-foreground">
              By setting up payment, you accept the pilot rates and authorize
              Crab to collect eligible invoices in Stripe test mode.
              {data.plan
                ? ` Cancellation includes ${data.plan.export_days} days of free read-only export.`
                : ""}
            </p>
          )}
          {data.cancellation_at !== null && (
            <p className="m-0 text-sm">
              Cancellation effective {date(data.cancellation_at)} UTC.
            </p>
          )}
          {data.export_ends_at !== null ? (
            <p className="m-0 text-sm">
              {data.status === "canceled"
                ? "Export access ended"
                : "Export access ends"}{" "}
              {date(data.export_ends_at)} UTC.
            </p>
          ) : null}
          {error && !showCancellation && (
            <p role="alert" className="m-0 text-sm text-destructive">
              {error}
            </p>
          )}
        </CardContent>
      </Card>
      <CurrentUsage
        usage={data.current_usage}
        exportDownloads={data.export_download_gib}
      />
      {data.usage && (
        <Card>
          <CardHeader>
            <CardTitle>Latest verified month</CardTitle>
            <CardDescription>
              {date(data.usage.period_start)} –{" "}
              {date(data.usage.period_end - 1)}
              {" UTC"}
            </CardDescription>
          </CardHeader>
          <CardContent>
            <dl className="m-0 grid gap-2 tabular-nums">
              <div className="flex justify-between gap-2">
                <dt>Retained storage</dt>
                <dd className="m-0">
                  {data.usage.storage_gib_months} GiB-month
                </dd>
              </div>
              <div className="flex justify-between gap-2">
                <dt>Downloads</dt>
                <dd className="m-0">{data.usage.download_gib} GiB</dd>
              </div>
              <EstimateLine
                label="Subtotal before tax"
                cents={data.usage.estimate_cents}
              />
            </dl>
          </CardContent>
        </Card>
      )}
      <RepositoryUsage endpoint={`${endpoint}/usage`} />
      <Card>
        <CardHeader>
          <CardTitle>Recent invoices</CardTitle>
          {!data.invoices.length && (
            <CardDescription>
              Invoices appear here after finalization.
            </CardDescription>
          )}
        </CardHeader>
        {data.invoices.length > 0 && (
          <CardContent>
            <ul className="m-0 list-none divide-y p-0">
              {data.invoices.map((invoice) => (
                <li
                  key={invoice.period_start}
                  className="flex flex-wrap justify-between gap-2 py-2"
                >
                  <span>
                    {date(invoice.period_start)} to{" "}
                    {date(invoice.period_end - 1)} UTC
                    {invoice.next_payment_at !== null && (
                      <span className="block text-sm text-muted-foreground">
                        Next payment {date(invoice.next_payment_at)} UTC
                      </span>
                    )}
                    {invoice.payment_issue !== null && (
                      <span className="block text-sm text-destructive">
                        {invoice.payment_issue === "action_required"
                          ? "Payment requires action"
                          : "Payment attempt failed"}
                      </span>
                    )}
                    {invoice.credited_cents > 0 && (
                      <span className="block text-sm text-muted-foreground">
                        {money(invoice.credited_cents)} credited
                      </span>
                    )}
                    {invoice.standalone_refund_cents > 0 ? (
                      <span className="block text-sm text-muted-foreground">
                        {money(invoice.standalone_refund_cents)} refunded
                      </span>
                    ) : null}
                    {invoice.disputed_cents !== null &&
                    invoice.dispute_status !== null ? (
                      <span className="block text-sm text-muted-foreground">
                        {money(invoice.disputed_cents)} dispute ·{" "}
                        {invoice.dispute_status.replaceAll("_", " ")}
                      </span>
                    ) : null}
                  </span>
                  <span className="flex items-center gap-2 tabular-nums">
                    <Badge variant="secondary">{invoice.status}</Badge>
                    <span>{money(invoice.total_cents)}</span>
                  </span>
                </li>
              ))}
            </ul>
          </CardContent>
        )}
      </Card>
    </>
  );
}

function RepositoryUsage({ endpoint }: { endpoint: string }) {
  const [open, setOpen] = useState(false);
  return (
    <Card>
      <CardContent>
        <details onToggle={(event) => setOpen(event.currentTarget.open)}>
          <summary className="cursor-pointer font-semibold">
            Usage by repository
          </summary>
          {open && <RepositoryUsagePage endpoint={endpoint} />}
        </details>
      </CardContent>
    </Card>
  );
}

function RepositoryUsagePage({ endpoint }: { endpoint: string }) {
  const [query, setQuery] = useState("");
  const page = useRequest<BillingRepositoryUsagePage>(`${endpoint}${query}`);
  const gib = (quantity: string | null) =>
    quantity === null ? "Unavailable" : `${quantity} GiB`;
  return (
    <div className="mt-3">
      <Result state={page} timingLabel="Repository usage">
        {(data) => (
          <div className="grid gap-3">
            <p className="m-0 text-sm text-muted-foreground">
              {date(data.period_start)} to {date(data.period_end - 1)} UTC.
              Storage figures come from the latest native integrity scan during
              this period.
            </p>
            {data.items.length ? (
              <div className="overflow-x-auto">
                <table className="w-full text-left text-sm tabular-nums">
                  <thead className="border-b text-muted-foreground">
                    <tr>
                      <th scope="col" className="p-2">
                        Repository
                      </th>
                      <th scope="col" className="p-2">
                        Downloads
                      </th>
                      <th scope="col" className="p-2">
                        Git storage
                      </th>
                      <th scope="col" className="p-2">
                        Xet storage
                      </th>
                      <th scope="col" className="p-2">
                        LFS storage
                      </th>
                      <th scope="col" className="p-2">
                        Storage measured
                      </th>
                    </tr>
                  </thead>
                  <tbody className="divide-y">
                    {data.items.map((row) => (
                      <tr key={row.repository}>
                        <th scope="row" className="p-2 font-medium">
                          {row.name ?? row.repository}
                        </th>
                        <td className="p-2">
                          {gib(row.downloaded_gib)}
                          {row.export_download_gib !== null ? (
                            <span className="block text-muted-foreground">
                              {row.export_download_gib} GiB free export
                            </span>
                          ) : null}
                        </td>
                        <td className="p-2">{gib(row.native_git_gib)}</td>
                        <td className="p-2">{gib(row.native_xet_gib)}</td>
                        <td className="p-2">{gib(row.native_lfs_gib)}</td>
                        <td className="p-2">
                          {row.storage_observed_at === null
                            ? "Unavailable"
                            : date(row.storage_observed_at)}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            ) : (
              <p className="m-0 text-sm">
                No usage has been observed for this period.
              </p>
            )}
            <div className="flex flex-wrap gap-2">
              {query && (
                <Button variant="outline" onClick={() => setQuery("")}>
                  First page
                </Button>
              )}
              {data.next && (
                <Button
                  variant="outline"
                  onClick={() => {
                    const params = new URLSearchParams({
                      period_start: String(data.period_start),
                      after: data.next ?? "",
                    });
                    setQuery(`?${params}`);
                  }}
                >
                  Next page
                </Button>
              )}
            </div>
          </div>
        )}
      </Result>
    </div>
  );
}

function CurrentUsage({
  usage,
  exportDownloads,
}: {
  usage: BillingCurrentUsage | null;
  exportDownloads: string | null;
}) {
  const quantity = (value: string | null, unit: string) =>
    value === null ? "Awaiting usage" : `${value} ${unit}`;
  const rows = usage
    ? [
        ["Observed downloads", quantity(usage.download_gib, "GiB")],
        [
          "Remaining download allowance",
          quantity(usage.remaining_download_gib, "GiB"),
        ],
        [
          "Estimated retained storage",
          quantity(usage.storage_gib_months, "GiB-month"),
        ],
        [
          "Remaining storage allowance",
          quantity(usage.remaining_storage_gib_months, "GiB-month"),
        ],
        [
          "Provisional subtotal before tax",
          usage.estimate_cents === null
            ? "Awaiting usage"
            : money(usage.estimate_cents),
        ],
      ]
    : [];
  if (exportDownloads !== null) {
    rows.push(["Free export downloads", `${exportDownloads} GiB`]);
  }
  return (
    <Card>
      <CardHeader>
        <CardTitle>Current usage</CardTitle>
        <CardDescription>
          {usage
            ? `${date(usage.period_start)} – ${date(usage.period_end - 1)} UTC`
            : "Usage appears after metering starts."}
        </CardDescription>
      </CardHeader>
      {rows.length > 0 && (
        <CardContent className="grid gap-3">
          <dl className="m-0 grid gap-2 tabular-nums">
            {rows.map(([label, value]) => (
              <div key={label} className="flex justify-between gap-3">
                <dt>{label}</dt>
                <dd className="m-0 text-right">{value}</dd>
              </div>
            ))}
          </dl>
          {usage && (
            <p className="m-0 text-sm text-muted-foreground">
              Updated {dateTime(usage.observed_through)} UTC.
              {usage.download_observed_at !== null
                ? ` Last download checkpoint ${dateTime(usage.download_observed_at)} UTC.`
                : ""}
              {usage.estimate_cents !== null
                ? " The subtotal includes this month’s plan charge and metered usage so far."
                : " The subtotal is pending while usage evidence is incomplete."}
            </p>
          )}
        </CardContent>
      )}
    </Card>
  );
}

function OrganizationBillingPlan({ data }: { data: BillingOverview }) {
  const rates = data.plan;
  const terms: Plan = rates
    ? {
        baseCents: rates.team_cents,
        includedStorage: rates.included_storage_gib_months,
        includedDownloads: rates.included_download_gib,
        storageCents: rates.storage_cents_per_gib_month,
        downloadCents: rates.download_cents_per_gib,
      }
    : preview;
  return (
    <>
      <h2 className="m-0 font-semibold tracking-tight">Plan</h2>
      <div className="grid min-w-0 items-start gap-5 xl:grid-cols-[minmax(0,1.15fr)_minmax(0,1fr)]">
        <Card>
          <CardHeader className="gap-2">
            <div className="flex flex-wrap items-center gap-2">
              <CardTitle>Crab Team</CardTitle>
              <Badge variant="secondary">
                {rates ? "Test pricing" : "Proposed pricing"}
              </Badge>
            </div>
            <p className="m-0 flex flex-wrap items-baseline gap-x-1.5 text-sm text-muted-foreground">
              <strong className="text-2xl font-semibold text-foreground tabular-nums">
                {money(terms.baseCents)}
              </strong>
              <span>USD per organization per month</span>
            </p>
            <CardDescription>
              Managed hosting with shared allowances for everyone in the
              organization.
            </CardDescription>
            {data.accepted_plan_revision !== null && (
              <p className="m-0 text-sm text-muted-foreground">
                Accepted rate revision {data.accepted_plan_revision}.
                {data.activated_at !== null &&
                  ` Effective ${date(data.activated_at)} UTC.`}
                {data.cancellation_at !== null &&
                  ` Cancellation effective ${date(data.cancellation_at)} UTC.`}
                {data.export_ends_at !== null &&
                  ` Export access ${data.status === "canceled" ? "ended" : "ends"} ${date(data.export_ends_at)} UTC.`}
              </p>
            )}
          </CardHeader>
          <CardContent>
            <dl className="m-0 divide-y border-y">
              <div className="grid gap-1 py-3">
                <dt className="text-sm font-medium">Retained storage</dt>
                <dd className="m-0 text-sm text-muted-foreground">
                  {terms.includedStorage} GiB-month included, then{" "}
                  {money(terms.storageCents)} per GiB-month
                </dd>
              </div>
              <div className="grid gap-1 py-3">
                <dt className="text-sm font-medium">Downloads</dt>
                <dd className="m-0 text-sm text-muted-foreground">
                  {terms.includedDownloads} GiB included, then{" "}
                  {money(terms.downloadCents)} per GiB
                </dd>
              </div>
            </dl>
            <p className="mt-3 mb-0 text-sm text-muted-foreground">
              Retained storage includes Git, LFS, Xet, release assets, and
              attachments. Crab measures it after compression and deduplication.
            </p>
          </CardContent>
        </Card>
        <PlanEstimate terms={terms} />
      </div>
    </>
  );
}

// Use integer thousandths for the preview so half-cent ties round consistently.
function parseUsage(input: string): number | null {
  if (!/^\d{1,9}(?:\.\d{1,3})?$/.test(input)) return null;
  const [whole, fraction = ""] = input.split(".");
  return Number(whole) * 1000 + Number(fraction.padEnd(3, "0"));
}

function PlanEstimate({ terms }: { terms: Plan }) {
  const [storage, setStorage] = useState(String(terms.includedStorage));
  const [downloads, setDownloads] = useState(String(terms.includedDownloads));
  const stored = parseUsage(storage);
  const delivered = parseUsage(downloads);
  const storageOverage =
    stored === null
      ? null
      : Math.round(
          (Math.max(0, stored - terms.includedStorage * 1000) *
            terms.storageCents) /
            1000,
        );
  const downloadOverage =
    delivered === null
      ? null
      : Math.round(
          (Math.max(0, delivered - terms.includedDownloads * 1000) *
            terms.downloadCents) /
            1000,
        );

  return (
    <Card>
      <CardHeader>
        <CardTitle>Estimate a month</CardTitle>
        <CardDescription>
          Illustrative estimate in USD, before tax.
        </CardDescription>
      </CardHeader>
      <CardContent className="grid gap-4">
        <FieldGroup className="gap-3">
          <UsageField
            id="plan-storage"
            label="Retained storage (GiB-month)"
            value={storage}
            invalid={stored === null}
            onChange={setStorage}
          />
          <UsageField
            id="plan-downloads"
            label="Downloads (GiB)"
            value={downloads}
            invalid={delivered === null}
            onChange={setDownloads}
          />
        </FieldGroup>
        <div className="grid gap-2" aria-live="polite">
          {storageOverage === null || downloadOverage === null ? (
            <p className="m-0 text-sm text-muted-foreground">
              Enter valid usage amounts to see an estimate.
            </p>
          ) : (
            <dl className="m-0 grid gap-2 text-sm tabular-nums">
              <EstimateLine label="Monthly plan" cents={terms.baseCents} />
              <EstimateLine label="Storage overage" cents={storageOverage} />
              <EstimateLine label="Download overage" cents={downloadOverage} />
              <div className="flex justify-between gap-2 border-t pt-2 font-semibold">
                <dt>Estimated total</dt>
                <dd className="m-0">
                  {money(terms.baseCents + storageOverage + downloadOverage)}
                </dd>
              </div>
            </dl>
          )}
        </div>
      </CardContent>
    </Card>
  );
}

function UsageField({
  id,
  label,
  value,
  invalid,
  onChange,
}: {
  id: string;
  label: string;
  value: string;
  invalid: boolean;
  onChange: (value: string) => void;
}) {
  const error = invalid && value !== "";
  return (
    <Field data-invalid={error || undefined}>
      <FieldLabel htmlFor={id}>{label}</FieldLabel>
      <Input
        id={id}
        inputMode="decimal"
        value={value}
        onChange={(event) => onChange(event.target.value)}
        aria-invalid={error || undefined}
        aria-describedby={error ? `${id}-error` : undefined}
      />
      {error && (
        <FieldError id={`${id}-error`}>
          Enter a non-negative amount with up to nine digits and three decimal
          places.
        </FieldError>
      )}
    </Field>
  );
}

function EstimateLine({ label, cents }: { label: string; cents: number }) {
  return (
    <div className="flex justify-between gap-2">
      <dt className="text-muted-foreground">{label}</dt>
      <dd className="m-0">{money(cents)}</dd>
    </div>
  );
}
