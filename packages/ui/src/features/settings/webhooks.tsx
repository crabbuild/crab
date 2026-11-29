import {
  CreateWebhookForm,
  ManagedWebhookForm,
  EventsForm,
  type EventType,
  type Subscription,
} from "./webhook-subscription";
import { Badge } from "@/components/ui/badge";
import { Disclosure } from "@/components/ui/collapsible";
import { FieldSelect } from "@/components/ui/field-select";
import { useState } from "react";
import { useMutation } from "@/components/discussion/mutations";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import { Field, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import { short } from "@/lib/format";
import { repoHref } from "@/lib/repository-route";

type Delivery = {
  id: string;
  event: string;
  thread?: number | null;
  detail?: string | null;
  ref?: string | null;
  action: string | null;
  issue: number | null;
  pull: number | null;
  comment: number | null;
  review: { number: number; commit_oid: string } | null;
  head_change: { before: string | null; after: string } | null;
  queued_at: number;
  status: "queued" | "sending" | "delivered" | "failed" | "cancelled";
  attempts: number;
  version: number;
  can_redeliver: boolean;
  recent_attempts: { at: number; http_status: number | null }[];
};

type DestinationItem = {
  id: string;
  url: string | null;
  managed?: boolean;
  active?: boolean;
  subscription?: Subscription | null;
};

type Webhooks = {
  event_types: EventType[];
  can_manage?: boolean;
  allow_http?: boolean;
  destinations: DestinationItem[];
  selected: string | null;
  destination: string | null;
  subscription: Subscription | null;
  active: boolean;
  failed_deliveries?: number;
  circuit_cooldown_seconds?: number | null;
  deliveries: Delivery[];
};

const timeFormat = new Intl.DateTimeFormat(undefined, {
  dateStyle: "medium",
  timeStyle: "medium",
});

function summarizeEvents(
  subscription: Subscription | null | undefined,
  catalog: EventType[],
): string {
  if (!subscription) return "Not subscribed";
  const activeLabels = catalog
    .filter(({ id }) => subscription[id] === true)
    .map(({ id, label }) => {
      const selected = subscription.operations?.[id];
      return selected
        ? `${label} (${selected.map((op) => op.replaceAll("_", " ")).join(", ")})`
        : label;
    });
  return activeLabels.length ? activeLabels.join(", ") : "No events";
}

export function OutboundWebhooks({
  repo,
  csrf,
}: {
  repo: Repository;
  csrf: string;
}) {
  const [destinationKey, setDestinationKey] = useState("");
  const [creating, setCreating] = useState(false);
  const selectedPath = (key: string) =>
    endpoint(repo, "settings/webhooks", { destination: key || undefined });
  const settings = useRequest<Webhooks>(selectedPath(destinationKey), repo.id);
  const mutation = useMutation(csrf, repo);
  const [secret, setSecret] = useState<string>();
  const [copied, setCopied] = useState(false);
  const [failedWindow, setFailedWindow] = useState("24");
  const [requeuedNotice, setRequeuedNotice] = useState<string | null>(null);

  async function change(key: string, body: object) {
    const result = await mutation.run<{
      destination?: string;
      secret?: string | null;
      deleted?: boolean;
      queued?: boolean;
      requeued?: number;
    }>(selectedPath(key), "POST", body);
    if (result) {
      if ("secret" in result) {
        setSecret(result.secret ?? undefined);
        setCopied(false);
      } else if (result.deleted) {
        setSecret(undefined);
        setCopied(false);
      }
      if (typeof result.requeued === "number") {
        setRequeuedNotice(
          result.requeued === 0
            ? "No failed deliveries matched that window."
            : `Queued ${result.requeued} failed ${result.requeued === 1 ? "delivery" : "deliveries"} for redelivery.`,
        );
      } else {
        setRequeuedNotice(null);
      }
      settings.retry();
    }
    return result;
  }

  return (
    <section className="settings-content" aria-labelledby="webhooks-title">
      <div className="settings-title">
        <div>
          <h2 id="webhooks-title">Webhooks</h2>
          <p>Send repository events to configured HTTP receivers.</p>
        </div>
        {settings.data?.can_manage &&
          !repo.archived &&
          settings.data.destinations.length > 0 &&
          !creating && (
            <Button
              size="sm"
              onClick={() => {
                mutation.reset();
                setCreating(true);
              }}
            >
              Add webhook
            </Button>
          )}
      </div>
      {secret && (
        <section
          className="settings-section grid gap-3 p-4"
          aria-labelledby="webhook-secret-title"
        >
          <h3 id="webhook-secret-title" className="font-semibold">
            Signing secret
          </h3>
          <label className="grid gap-1 text-sm">
            Copy this secret to your receiver.
            <Input readOnly value={secret} className="font-mono" />
          </label>
          <div className="flex flex-wrap gap-2">
            <Button
              className="w-fit"
              size="sm"
              variant="outline"
              onClick={() => {
                void navigator.clipboard?.writeText(secret);
                setCopied(true);
              }}
            >
              {copied ? "Copied" : "Copy secret"}
            </Button>
            <Button
              className="w-fit"
              size="sm"
              variant="outline"
              onClick={() => {
                setSecret(undefined);
                setCopied(false);
              }}
            >
              Hide secret
            </Button>
          </div>
        </section>
      )}
      {mutation.error && (
        <div
          className="settings-section flex flex-col items-start gap-3 p-4 text-sm text-destructive"
          role="alert"
        >
          <p>{mutation.error}</p>
          {mutation.status === 409 && (
            <Button
              variant="outline"
              onClick={() => {
                mutation.reset();
                settings.retry();
              }}
            >
              Reload webhook settings
            </Button>
          )}
        </div>
      )}
      <Result state={settings} timingLabel="Outgoing webhooks">
        {({
          event_types,
          can_manage = false,
          allow_http = false,
          destinations,
          selected,
          destination,
          subscription,
          active,
          failed_deliveries = 0,
          circuit_cooldown_seconds = null,
          deliveries,
        }) => {
          const selectedItem =
            destinations.find((item) => item.id === selected) ?? null;
          const isManaged = selectedItem?.managed === true;
          const hasManaged = destinations.some((item) => item.managed);
          const showCreate =
            can_manage &&
            !repo.archived &&
            (creating || destinations.length === 0);

          return (
            <>
              {showCreate && (
                <section
                  className="settings-section"
                  aria-labelledby="add-webhook-title"
                >
                  <header>
                    <div>
                      <h3 id="add-webhook-title" className="font-semibold">
                        Add webhook
                      </h3>
                    </div>
                    {destinations.length > 0 && (
                      <Button
                        size="sm"
                        variant="outline"
                        disabled={mutation.pending}
                        onClick={() => {
                          mutation.reset();
                          setCreating(false);
                        }}
                      >
                        Cancel
                      </Button>
                    )}
                  </header>
                  <CreateWebhookForm
                    catalog={event_types}
                    allowHttp={allow_http}
                    pending={mutation.pending}
                    onCreate={async (payload) => {
                      const result = await change("", payload);
                      if (result?.destination) {
                        setDestinationKey(result.destination);
                        setCreating(false);
                      }
                    }}
                  />
                </section>
              )}

              {destinations.length > 0 && hasManaged && (
                <section
                  className="settings-section"
                  aria-labelledby="configured-webhooks-title"
                >
                  <header>
                    <div>
                      <h3
                        id="configured-webhooks-title"
                        className="font-semibold"
                      >
                        Configured webhooks
                      </h3>
                    </div>
                  </header>
                  <ul className="divide-y">
                    {destinations.map((item) => {
                      const itemSelected = item.id === selected;
                      const itemSub = item.subscription ?? null;
                      const itemActive =
                        item.active ??
                        Boolean(
                          itemSub && itemSub.active !== false && item.url,
                        );
                      return (
                        <li key={item.id}>
                          <button
                            type="button"
                            aria-current={itemSelected ? "page" : undefined}
                            className="flex w-full flex-wrap items-center justify-between gap-2 px-4 py-3 text-left text-sm hover:bg-muted/50 aria-[current=page]:bg-muted"
                            onClick={() => {
                              setSecret(undefined);
                              setCopied(false);
                              mutation.reset();
                              setCreating(false);
                              setDestinationKey(item.id);
                            }}
                          >
                            <div className="min-w-0 flex-1 grid gap-1">
                              <span className="font-mono break-all">
                                {item.url ??
                                  `Former destination ${short(item.id)}`}
                              </span>
                              <span className="text-xs text-muted-foreground">
                                {summarizeEvents(itemSub, event_types)}
                              </span>
                            </div>
                            <div className="flex flex-wrap items-center gap-1.5">
                              {!item.managed && (
                                <Badge variant="outline">Operator</Badge>
                              )}
                              <Badge
                                variant={itemActive ? "success" : "secondary"}
                              >
                                {itemActive
                                  ? "Active"
                                  : itemSub
                                    ? "Paused"
                                    : "Inactive"}
                              </Badge>
                            </div>
                          </button>
                        </li>
                      );
                    })}
                  </ul>
                </section>
              )}

              {(destinations.length > 0 || !can_manage) && (
                <section
                  className="settings-section"
                  aria-labelledby="webhook-destination"
                >
                  <header>
                    <div className="min-w-0">
                      <h3 id="webhook-destination" className="font-semibold">
                        Destination
                      </h3>
                      <p className="mt-1 text-sm wrap-anywhere">
                        {destination ??
                          (selected
                            ? "This destination is no longer approved."
                            : "Ask your Crab operator to configure a receiver for this repository.")}
                      </p>
                    </div>
                    {selected && !isManaged && subscription && (
                      <Button
                        size="sm"
                        variant="outline"
                        disabled={mutation.pending}
                        onClick={() =>
                          void change(selected, {
                            kind: "disable",
                            expected: subscription.id,
                          })
                        }
                      >
                        Disable webhook
                      </Button>
                    )}
                    {selected &&
                      isManaged &&
                      subscription &&
                      !repo.archived && (
                        <Button
                          size="sm"
                          variant="outline"
                          disabled={mutation.pending}
                          onClick={async () => {
                            const result = await change(selected, {
                              kind: "delete",
                              expected: subscription.id,
                            });
                            if (result) {
                              setDestinationKey("");
                            }
                          }}
                        >
                          Delete webhook
                        </Button>
                      )}
                  </header>
                  <div className="divide-y">
                    {!hasManaged && destinations.length > 1 && (
                      <Field className="min-w-0 p-4">
                        <FieldLabel htmlFor="webhook-destination-picker">
                          Webhook destination
                        </FieldLabel>
                        <FieldSelect
                          id="webhook-destination-picker"
                          className="w-full max-w-xl"
                          value={selected ?? ""}
                          disabled={mutation.pending}
                          onValueChange={(nextValue) => {
                            setSecret(undefined);
                            setCopied(false);
                            mutation.reset();
                            setDestinationKey(nextValue);
                          }}
                          options={[
                            ...destinations.map(({ id, url }) => ({
                              value: id,
                              label: url ?? `Former destination ${short(id)}`,
                            })),
                          ]}
                        />
                      </Field>
                    )}
                    {selected &&
                    isManaged &&
                    subscription &&
                    destination &&
                    !repo.archived ? (
                      <ManagedWebhookForm
                        catalog={event_types}
                        key={`${selected}:${subscription.id}`}
                        url={destination}
                        subscription={subscription}
                        allowHttp={allow_http}
                        pending={mutation.pending}
                        onSave={(body) => change(selected, body)}
                      />
                    ) : (
                      selected &&
                      !isManaged &&
                      destination &&
                      !repo.archived && (
                        <EventsForm
                          catalog={event_types}
                          key={`${selected}:${subscription?.id ?? ""}`}
                          subscription={subscription}
                          pending={mutation.pending}
                          change={(body) => change(selected, body)}
                        />
                      )
                    )}
                  </div>
                </section>
              )}

              {selected && (
                <section
                  className="settings-section"
                  aria-labelledby="webhook-deliveries"
                >
                  <header>
                    <div>
                      <h3 id="webhook-deliveries" className="font-semibold">
                        Recent deliveries
                      </h3>
                      {failed_deliveries > 0 && (
                        <p className="mt-1 text-xs text-muted-foreground">
                          {failed_deliveries} failed{" "}
                          {failed_deliveries === 1 ? "delivery" : "deliveries"}{" "}
                          retained in dead-letter storage.
                        </p>
                      )}
                      {circuit_cooldown_seconds != null && (
                        <p className="mt-1 text-xs text-destructive">
                          Circuit open: automatic retries paused for ~
                          {circuit_cooldown_seconds}s after consecutive
                          failures.
                        </p>
                      )}
                      {requeuedNotice && (
                        <p className="mt-1 text-xs text-muted-foreground">
                          {requeuedNotice}
                        </p>
                      )}
                    </div>
                    <div className="flex flex-wrap items-center gap-2">
                      {active && !repo.archived && failed_deliveries > 0 && (
                        <>
                          <FieldSelect
                            id="webhook-failed-window"
                            aria-label="Failed delivery window"
                            className="h-8 w-auto min-w-[140px]"
                            value={failedWindow}
                            disabled={mutation.pending}
                            onValueChange={setFailedWindow}
                            options={[
                              { value: "1", label: "Last 1 hour" },
                              { value: "6", label: "Last 6 hours" },
                              { value: "24", label: "Last 24 hours" },
                              { value: "168", label: "Last 7 days" },
                              { value: "all", label: "All retained" },
                            ]}
                          />
                          <Button
                            size="sm"
                            variant="outline"
                            disabled={mutation.pending}
                            onClick={() =>
                              void change(selected, {
                                kind: "redeliver_failed",
                                since_hours:
                                  failedWindow === "all"
                                    ? null
                                    : Number(failedWindow),
                              })
                            }
                          >
                            Redeliver failed
                          </Button>
                        </>
                      )}
                      <Button
                        size="sm"
                        variant="outline"
                        onClick={settings.retry}
                      >
                        Refresh deliveries
                      </Button>
                    </div>
                  </header>
                  {deliveries.length ? (
                    <ul className="divide-y">
                      {deliveries.map((delivery) => {
                        const number = delivery.pull ?? delivery.issue;
                        const issue = delivery.pull === null;
                        const anchor = delivery.review
                          ? `#pullrequestreview-${delivery.review.number}`
                          : delivery.comment != null
                            ? `#issuecomment-${delivery.comment}`
                            : delivery.thread != null
                              ? `#review-thread-${delivery.thread}`
                              : "";
                        const commit =
                          delivery.review?.commit_oid ??
                          delivery.head_change?.after;
                        const href =
                          number == null
                            ? null
                            : repoHref(repo, {
                                view: issue ? "issues" : "pulls",
                                issue: issue ? String(number) : undefined,
                                pull: issue ? undefined : String(number),
                                pull_tab:
                                  delivery.thread != null ? "files" : undefined,
                                thread:
                                  delivery.thread != null
                                    ? String(delivery.thread)
                                    : undefined,
                                repository_id: repo.id,
                              });
                        return (
                          <li
                            className="grid min-w-0 gap-3 p-4"
                            key={delivery.id}
                          >
                            <div className="flex flex-wrap items-center justify-between gap-2">
                              <div className="grid gap-1">
                                <strong className="text-sm capitalize">
                                  {delivery.action === "synchronize"
                                    ? "Pull request head updated"
                                    : [
                                        event_types.find(
                                          ({ id }) => id === delivery.event,
                                        )?.delivery_label,
                                        delivery.action?.replaceAll("_", " "),
                                      ]
                                        .filter(Boolean)
                                        .join(" ")}
                                </strong>
                                <span className="text-sm text-muted-foreground">
                                  <span className="capitalize">
                                    {delivery.status}
                                  </span>{" "}
                                  · {timeFormat.format(delivery.queued_at)}
                                </span>
                              </div>
                              {active && delivery.can_redeliver && (
                                <Button
                                  size="sm"
                                  variant="outline"
                                  disabled={mutation.pending}
                                  onClick={() =>
                                    void change(selected, {
                                      kind: "redeliver",
                                      id: delivery.id,
                                      version: delivery.version,
                                    })
                                  }
                                >
                                  Redeliver
                                </Button>
                              )}
                            </div>
                            {delivery.detail && (
                              <p className="wrap-anywhere text-sm">
                                {delivery.detail}
                              </p>
                            )}
                            {delivery.ref && (
                              <code className="wrap-anywhere text-sm">
                                {delivery.ref}
                              </code>
                            )}
                            {href && (
                              <Link
                                href={`${href}${anchor}`}
                                className="w-fit text-sm underline underline-offset-2"
                              >
                                {issue ? "Issue" : "Pull request"} #{number}
                                {delivery.comment != null &&
                                  ` · Comment #${delivery.comment}`}
                                {delivery.review &&
                                  ` · Review #${delivery.review.number}`}
                                {delivery.thread != null &&
                                  ` · Thread #${delivery.thread}`}
                              </Link>
                            )}
                            {commit && (
                              <p className="text-sm">
                                {delivery.review
                                  ? "Reviewed commit"
                                  : "Head commit"}{" "}
                                <code title={commit}>{short(commit)}</code>
                              </p>
                            )}
                            <Disclosure
                              className="text-sm"
                              summaryClassName="w-fit cursor-pointer font-medium"
                              summary={
                                <>
                                  Delivery details · {delivery.attempts}{" "}
                                  {delivery.attempts === 1
                                    ? "attempt"
                                    : "attempts"}
                                </>
                              }
                            >
                              <p className="mt-2 wrap-anywhere font-mono text-xs">
                                {delivery.id}
                              </p>
                              <ul className="mt-2 grid gap-1 text-xs text-muted-foreground">
                                {delivery.recent_attempts.map(
                                  (attempt, index) => (
                                    <li key={`${attempt.at}-${index}`}>
                                      {timeFormat.format(attempt.at)} ·{" "}
                                      {attempt.http_status === null
                                        ? "No HTTP response"
                                        : `HTTP ${attempt.http_status}`}
                                    </li>
                                  ),
                                )}
                              </ul>
                            </Disclosure>
                          </li>
                        );
                      })}
                    </ul>
                  ) : (
                    <p className="p-4 text-sm text-muted-foreground">
                      No outgoing deliveries yet.
                    </p>
                  )}
                </section>
              )}
            </>
          );
        }}
      </Result>
    </section>
  );
}
