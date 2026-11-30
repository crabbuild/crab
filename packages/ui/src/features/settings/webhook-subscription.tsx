import { useId, useState, type FormEvent } from "react";
import { useSubmission } from "@/components/discussion/hooks";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { FieldSelect } from "@/components/ui/field-select";
import {
  Field,
  FieldDescription,
  FieldLabel,
  FieldLegend,
  FieldSet,
} from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group";

export type EventType = {
  id: string;
  label: string;
  delivery_label: string;
  description: string;
  operations: string[];
  operation_details: { id: string; label: string; description: string }[];
};
type EventFlags = Record<string, boolean>;
type Operations = Record<string, string[]>;
export type Subscription = {
  id: string;
  active?: boolean;
  operations?: Operations;
  [key: string]: string | boolean | Operations | undefined;
};

function eventFlags(
  catalog: EventType[],
  subscription?: Subscription | null,
): EventFlags {
  return Object.fromEntries(
    catalog.map(({ id }) => [
      id,
      subscription
        ? subscription[id] === true
        : id === "push" || id === "pull_request",
    ]),
  );
}

function validSelection(events: EventFlags, operations: Operations): boolean {
  return (
    Object.values(events).some(Boolean) &&
    Object.values(operations).every((selected) => selected.length > 0)
  );
}

function EventSelection({
  catalog,
  events,
  operations,
  pending,
  onChange,
  onOperationsChange,
}: {
  catalog: EventType[];
  events: EventFlags;
  operations: Operations;
  pending: boolean;
  onChange: (next: EventFlags) => void;
  onOperationsChange: (next: Operations) => void;
}) {
  const id = useId();
  const [selection, setSelection] = useState(() =>
    Object.keys(operations).length > 0
      ? "custom"
      : catalog.every(({ id }) => events[id])
        ? "all"
        : events.push &&
            catalog
              .filter(({ id }) => id !== "push")
              .every(({ id }) => !events[id])
          ? "push"
          : "custom",
  );

  function select(value: string) {
    setSelection(value);
    if (value === "custom") return;
    onChange(
      Object.fromEntries(
        catalog.map(({ id }) => [id, value === "all" || id === "push"]),
      ),
    );
    onOperationsChange({});
  }

  function allOperations(event: string) {
    const next = { ...operations };
    delete next[event];
    onOperationsChange(next);
  }

  return (
    <FieldSet className="gap-3">
      <FieldLegend id={id} variant="label">
        Which events should trigger this webhook?
      </FieldLegend>
      <RadioGroup
        aria-labelledby={id}
        value={selection}
        onValueChange={select}
        disabled={pending}
      >
        {[
          ["push", "Just Git pushes"],
          ["all", "Send all supported events"],
          ["custom", "Let me select individual events"],
        ].map(([value, label]) => (
          <label key={value} className="flex items-center gap-2 text-sm">
            <RadioGroupItem value={value} />
            {label}
          </label>
        ))}
      </RadioGroup>
      <FieldDescription>
        Choose event types, then pick which changes should send a webhook. New
        event types require updating your selection.
      </FieldDescription>
      {selection === "custom" && (
        <div className="grid divide-y ps-6">
          {catalog.map(
            ({
              id: event,
              label,
              description,
              operations: available,
              operation_details,
            }) => (
              <div key={event} className="grid min-w-0 gap-2 py-3 first:pt-0">
                <label className="flex items-center gap-2 text-sm">
                  <Checkbox
                    checked={events[event]}
                    disabled={pending}
                    aria-describedby={`${id}-${event}`}
                    onCheckedChange={(checked) => {
                      onChange({ ...events, [event]: checked === true });
                      if (checked !== true) allOperations(event);
                    }}
                  />
                  {label}
                </label>
                <FieldDescription id={`${id}-${event}`} className="ps-6">
                  {description}
                </FieldDescription>
                {events[event] && available.length > 0 && (
                  <div className="grid min-w-0 gap-2 ps-6">
                    <FieldSelect
                      id={`${id}-${event}-operations`}
                      aria-label={`${label}: changes to send`}
                      className="w-full sm:w-64"
                      value={operations[event] ? "selected" : "all"}
                      disabled={pending}
                      options={[
                        { value: "all", label: "All changes" },
                        { value: "selected", label: "Choose specific changes" },
                      ]}
                      onValueChange={(value) =>
                        value === "all"
                          ? allOperations(event)
                          : onOperationsChange({
                              ...operations,
                              [event]: [...available],
                            })
                      }
                    />
                    {operations[event] && (
                      <FieldSet className="gap-2">
                        <FieldLegend variant="label" className="text-xs">
                          <span className="sr-only">{label}: </span>Send for
                          these changes
                        </FieldLegend>
                        <div className="flex flex-wrap gap-2">
                          <Button
                            type="button"
                            size="sm"
                            variant="outline"
                            disabled={pending}
                            aria-label={`${label}: select all changes`}
                            onClick={() =>
                              onOperationsChange({
                                ...operations,
                                [event]: [...available],
                              })
                            }
                          >
                            Select all
                          </Button>
                          <Button
                            type="button"
                            size="sm"
                            variant="outline"
                            disabled={pending}
                            aria-label={`${label}: clear selection`}
                            onClick={() =>
                              onOperationsChange({ ...operations, [event]: [] })
                            }
                          >
                            Clear selection
                          </Button>
                        </div>
                        <FieldDescription>
                          {operations[event].length} of {available.length}{" "}
                          selected
                        </FieldDescription>
                        <div className="grid gap-x-6 gap-y-3 sm:grid-cols-2">
                          {operation_details.map((operation) => (
                            <label
                              key={operation.id}
                              className="flex items-start gap-2 text-sm"
                            >
                              <Checkbox
                                className="mt-0.5 shrink-0"
                                aria-labelledby={`${id}-${event}-${operation.id}-label`}
                                aria-describedby={`${id}-${event}-${operation.id}-description`}
                                disabled={pending}
                                checked={operations[event].includes(
                                  operation.id,
                                )}
                                onCheckedChange={(checked) =>
                                  onOperationsChange({
                                    ...operations,
                                    [event]:
                                      checked === true
                                        ? [...operations[event], operation.id]
                                        : operations[event].filter(
                                            (selected) =>
                                              selected !== operation.id,
                                          ),
                                  })
                                }
                              />
                              <span className="grid min-w-0 gap-0.5">
                                <span
                                  id={`${id}-${event}-${operation.id}-label`}
                                  className="font-medium"
                                >
                                  {operation.label}
                                </span>
                                <span
                                  id={`${id}-${event}-${operation.id}-description`}
                                  className="text-xs leading-relaxed text-muted-foreground"
                                >
                                  {operation.description}
                                </span>
                              </span>
                            </label>
                          ))}
                        </div>
                        {operations[event].length === 0 && (
                          <p role="status" className="text-sm text-destructive">
                            Select at least one change for {label.toLowerCase()}
                            .
                          </p>
                        )}
                      </FieldSet>
                    )}
                  </div>
                )}
              </div>
            ),
          )}
          {!Object.values(events).some(Boolean) && (
            <p role="status" className="text-sm text-destructive">
              Choose at least one event.
            </p>
          )}
        </div>
      )}
    </FieldSet>
  );
}

export function CreateWebhookForm({
  catalog,
  allowHttp,
  pending,
  onCancel,
  onCreate,
}: {
  catalog: EventType[];
  allowHttp: boolean;
  pending: boolean;
  onCancel?: () => void;
  onCreate: (payload: object) => Promise<void>;
}) {
  const requestId = useSubmission();
  const [url, setUrl] = useState("");
  const [active, setActive] = useState(true);
  const [events, setEvents] = useState(() => eventFlags(catalog, undefined));
  const [operations, setOperations] = useState<Operations>({});

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const intent = {
      kind: "create",
      url: url.trim(),
      active,
      ...events,
      operations,
    };
    void onCreate({ ...intent, id: requestId(intent) });
  }

  return (
    <form className="grid gap-4 p-4" onSubmit={submit}>
      <Field>
        <FieldLabel htmlFor="webhook-new-url">Payload URL</FieldLabel>
        <Input
          id="webhook-new-url"
          type="url"
          required
          value={url}
          disabled={pending}
          onChange={(event) => setUrl(event.target.value)}
          placeholder={
            allowHttp
              ? "http://127.0.0.1:9000/events"
              : "https://ci.example.com/events"
          }
        />
        <FieldDescription>
          {allowHttp
            ? "Crab signs JSON POST deliveries with X-Hub-Signature-256."
            : "Requires HTTPS on a public host. Crab signs JSON POST deliveries with X-Hub-Signature-256."}
        </FieldDescription>
      </Field>
      <label className="flex items-center gap-2 text-sm">
        <Checkbox
          checked={active}
          onCheckedChange={(checked) => setActive(checked === true)}
        />{" "}
        Active (deliver events to this webhook)
      </label>
      <EventSelection
        catalog={catalog}
        events={events}
        operations={operations}
        pending={pending}
        onChange={setEvents}
        onOperationsChange={setOperations}
      />
      <div className="flex flex-wrap gap-2">
        <Button
          type="submit"
          disabled={
            pending || !url.trim() || !validSelection(events, operations)
          }
        >
          Create webhook
        </Button>
        {onCancel && (
          <Button
            type="button"
            variant="outline"
            disabled={pending}
            onClick={onCancel}
          >
            Cancel
          </Button>
        )}
      </div>
    </form>
  );
}

export function ManagedWebhookForm({
  catalog,
  url: initialUrl,
  subscription,
  allowHttp,
  pending,
  onSave,
}: {
  catalog: EventType[];
  url: string;
  subscription: Subscription;
  allowHttp: boolean;
  pending: boolean;
  onSave: (payload: object) => Promise<unknown>;
}) {
  const requestId = useSubmission();
  const [url, setUrl] = useState(initialUrl);
  const [active, setActive] = useState(subscription.active ?? true);
  const [rotateSecret, setRotateSecret] = useState(false);
  const [events, setEvents] = useState(() => eventFlags(catalog, subscription));
  const [operations, setOperations] = useState<Operations>(
    () => subscription?.operations ?? {},
  );

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const intent = {
      kind: "update",
      expected: subscription.id,
      url: url.trim(),
      active,
      rotate_secret: rotateSecret,
      ...events,
      operations,
    };
    void onSave({ ...intent, id: requestId(intent) });
  }

  return (
    <form className="grid gap-4 p-4" onSubmit={submit}>
      <Field>
        <FieldLabel htmlFor="webhook-edit-url">Payload URL</FieldLabel>
        <Input
          id="webhook-edit-url"
          type="url"
          required
          value={url}
          disabled={pending}
          onChange={(event) => setUrl(event.target.value)}
          placeholder={
            allowHttp
              ? "http://127.0.0.1:9000/events"
              : "https://ci.example.com/events"
          }
        />
      </Field>
      <label className="flex items-center gap-2 text-sm">
        <Checkbox
          checked={active}
          onCheckedChange={(checked) => setActive(checked === true)}
        />{" "}
        Active (deliver events to this webhook)
      </label>
      <EventSelection
        catalog={catalog}
        events={events}
        operations={operations}
        pending={pending}
        onChange={setEvents}
        onOperationsChange={setOperations}
      />
      <div className="grid gap-1">
        <label className="flex items-center gap-2 text-sm">
          <Checkbox
            checked={rotateSecret}
            onCheckedChange={(checked) => setRotateSecret(checked === true)}
          />{" "}
          Rotate signing secret
        </label>
        <FieldDescription className="ps-5">
          Saving cancels queued retries for the prior settings and keeps your
          existing secret unless rotation is selected.
        </FieldDescription>
      </div>
      <Button
        className="w-fit"
        type="submit"
        disabled={pending || !url.trim() || !validSelection(events, operations)}
      >
        {rotateSecret ? "Save with new secret" : "Save changes"}
      </Button>
    </form>
  );
}

export function EventsForm({
  catalog,
  subscription,
  pending,
  change,
}: {
  catalog: EventType[];
  subscription: Subscription | null;
  pending: boolean;
  change: (payload: object) => Promise<unknown>;
}) {
  const requestId = useSubmission();
  const [events, setEvents] = useState(() => eventFlags(catalog, subscription));
  const [operations, setOperations] = useState<Operations>(
    () => subscription?.operations ?? {},
  );

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const intent = {
      kind: "configure",
      expected: subscription?.id ?? null,
      ...events,
      operations,
    };
    void change({ ...intent, id: requestId(intent) });
  }
  return (
    <form className="grid gap-4 p-4" onSubmit={submit}>
      <EventSelection
        catalog={catalog}
        events={events}
        operations={operations}
        pending={pending}
        onChange={setEvents}
        onOperationsChange={setOperations}
      />
      {subscription && (
        <p className="text-sm text-muted-foreground">
          Saving replaces the signing secret and cancels outstanding deliveries
          for this subscription.
        </p>
      )}
      <Button
        className="w-fit"
        type="submit"
        disabled={pending || !validSelection(events, operations)}
      >
        {subscription ? "Save with new secret" : "Enable webhook"}
      </Button>
    </form>
  );
}
