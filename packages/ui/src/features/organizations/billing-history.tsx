import { useEffect, useState } from "react";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent } from "@/components/ui/card";
import { useRequest } from "@/lib/api";
import type {
  BillingInvoice,
  BillingInvoicePage,
  BillingRepositoryUsagePage,
} from "@/lib/contracts";
import { isStaleRequest, useRequestLifetime } from "@/lib/request-lifetime";
import { openStripe } from "./billing-stripe";
import { date, money } from "./billing-format";

type BillingActions = { endpoint: string; csrf: string; recheck: () => void };

export function BillingHistory({
  endpoint,
  csrf,
}: Omit<BillingActions, "recheck">) {
  const [after, setAfter] = useState<string | null>(null);
  const query = after ? `?${new URLSearchParams({ after })}` : "";
  const page = useRequest<BillingInvoicePage>(
    `${endpoint}/invoices${query}`,
    undefined,
    undefined,
    {
      interval: (data) =>
        data.items.some((invoice) => invoice.status === "open") ? 30_000 : null,
    },
  );
  return (
    <>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h2 className="m-0 font-semibold tracking-tight">Invoice history</h2>
        <Button variant="outline" asChild>
          <Link href="?tab=billing">Back to billing</Link>
        </Button>
      </div>
      <Result state={page} timingLabel="Invoice history">
        {(data) => (
          <Card>
            <CardContent className="grid gap-3">
              {data.items.length ? (
                <InvoiceList
                  invoices={data.items}
                  endpoint={endpoint}
                  csrf={csrf}
                  recheck={page.retry}
                  history
                />
              ) : (
                <p className="m-0">No invoices in this period.</p>
              )}
              <div className="flex flex-wrap gap-2">
                {after && (
                  <Button variant="outline" onClick={() => setAfter(null)}>
                    Latest invoices
                  </Button>
                )}
                {data.next && (
                  <Button variant="outline" onClick={() => setAfter(data.next)}>
                    Older invoices
                  </Button>
                )}
              </div>
            </CardContent>
          </Card>
        )}
      </Result>
    </>
  );
}

export function InvoiceList({
  invoices,
  history,
  ...actions
}: BillingActions & {
  invoices: BillingInvoice[];
  history?: boolean;
}) {
  const [period, setPeriod] = useState<number | null>(null);
  return (
    <ul className="m-0 list-none divide-y p-0">
      {invoices.map((invoice) => (
        <li
          key={invoice.period_start}
          className="flex flex-wrap justify-between gap-2 py-2"
        >
          <span>
            {date(invoice.period_start)} to {date(invoice.period_end - 1)} UTC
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
          {invoice.status === "open" && (
            <InvoicePayment
              key={invoice.period_start}
              invoice={invoice}
              {...actions}
            />
          )}
          {history && (
            <div className="w-full">
              <Button
                size="sm"
                variant="outline"
                aria-expanded={period === invoice.period_start}
                onClick={() =>
                  setPeriod(
                    period === invoice.period_start
                      ? null
                      : invoice.period_start,
                  )
                }
              >
                {period === invoice.period_start ? "Hide" : "View"} repository
                usage
                <span className="sr-only">
                  {" "}
                  for {date(invoice.period_start)} UTC
                </span>
              </Button>
              {period === invoice.period_start && (
                <RepositoryUsagePage
                  key={period}
                  endpoint={`${actions.endpoint}/usage`}
                  recheck={actions.recheck}
                  period={period}
                />
              )}
            </div>
          )}
        </li>
      ))}
    </ul>
  );
}

function InvoicePayment({
  invoice,
  endpoint,
  csrf,
  recheck,
}: BillingActions & { invoice: BillingInvoice }) {
  const capture = useRequestLifetime({ scope: endpoint, route: true });
  const [pending, setPending] = useState(false);
  const [failed, setFailed] = useState(false);
  async function open() {
    const lifetime = capture();
    setPending(true);
    setFailed(false);
    try {
      await openStripe(
        lifetime,
        endpoint,
        csrf,
        { period_start: invoice.period_start },
        recheck,
      );
    } catch (error) {
      if (!isStaleRequest(error)) setFailed(true);
    } finally {
      if (lifetime.current()) setPending(false);
    }
  }
  return (
    <div className="w-full">
      <Button
        size="sm"
        variant="outline"
        disabled={pending}
        onClick={() => void open()}
      >
        {pending
          ? "Opening Stripe…"
          : invoice.payment_issue
            ? "Resolve payment"
            : "View invoice on Stripe"}
        <span className="sr-only"> for {date(invoice.period_start)} UTC</span>
      </Button>
      {failed && (
        <p role="alert" className="mt-1 text-sm text-destructive">
          Could not open this invoice. Try again.
        </p>
      )}
    </div>
  );
}

export function RepositoryUsage({
  endpoint,
  recheck,
}: {
  endpoint: string;
  recheck: () => void;
}) {
  const [open, setOpen] = useState(false);
  return (
    <Card>
      <CardContent>
        <details onToggle={(event) => setOpen(event.currentTarget.open)}>
          <summary className="cursor-pointer font-semibold">
            Usage by repository
          </summary>
          {open && (
            <RepositoryUsagePage endpoint={endpoint} recheck={recheck} />
          )}
        </details>
      </CardContent>
    </Card>
  );
}

const usageColumns = [
  "Downloads",
  "Git storage",
  "Xet storage",
  "LFS storage",
  "Storage measured",
];

function RepositoryUsagePage({
  endpoint,
  period,
  recheck,
}: {
  endpoint: string;
  recheck: () => void;
  period?: number;
}) {
  const first = period === undefined ? "" : `?period_start=${period}`;
  const [query, setQuery] = useState(first);
  const page = useRequest<BillingRepositoryUsagePage>(`${endpoint}${query}`);
  // A denied drill-down invalidates the parent finance view as well.
  useEffect(() => {
    if (page.unavailable) recheck();
  }, [page.unavailable, recheck]);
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
              <div
                className="overflow-x-auto"
                role="region"
                aria-label="Repository usage"
                tabIndex={0}
              >
                <table className="w-full text-left text-sm tabular-nums max-md:block">
                  <thead className="border-b text-muted-foreground max-md:sr-only">
                    <tr>
                      <th scope="col" className="p-2">
                        Repository
                      </th>
                      {usageColumns.map((label) => (
                        <th key={label} scope="col" className="p-2">
                          {label}
                        </th>
                      ))}
                    </tr>
                  </thead>
                  <tbody className="divide-y max-md:block">
                    {data.items.map((row) => {
                      const cells = [
                        <>
                          {gib(row.downloaded_gib)}
                          {row.export_download_gib !== null && (
                            <span className="block text-muted-foreground">
                              {row.export_download_gib} GiB free export
                            </span>
                          )}
                        </>,
                        gib(row.native_git_gib),
                        gib(row.native_xet_gib),
                        gib(row.native_lfs_gib),
                        row.storage_observed_at === null
                          ? "Unavailable"
                          : date(row.storage_observed_at),
                      ];
                      return (
                        <tr
                          key={row.repository}
                          className="max-md:grid max-md:gap-1 max-md:py-2"
                        >
                          <th
                            scope="row"
                            className="font-medium wrap-anywhere md:p-2"
                          >
                            {row.name ?? row.repository}
                          </th>
                          {usageColumns.map((label, i) => (
                            <td
                              key={label}
                              className="max-md:flex max-md:justify-between max-md:gap-2 md:p-2"
                            >
                              <span
                                className="text-muted-foreground md:hidden"
                                aria-hidden="true"
                              >
                                {label}
                              </span>
                              <span className="max-md:text-right">
                                {cells[i]}
                              </span>
                            </td>
                          ))}
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
            ) : (
              <p className="m-0 text-sm">
                No usage has been observed for this period.
              </p>
            )}
            <div className="flex flex-wrap gap-2">
              {query !== first && (
                <Button variant="outline" onClick={() => setQuery(first)}>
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
