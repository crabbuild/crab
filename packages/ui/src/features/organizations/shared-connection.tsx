import { useState, type FormEvent } from "react";
import {
  CheckCircleFillIcon,
  AlertIcon,
  DotFillIcon,
} from "@primer/octicons-react";
import { useMutation } from "@/components/discussion/mutations";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { ProviderMark } from "@/features/settings/provider-mark";
import { NetlifyAccess } from "@/features/settings/netlify-access";
import type {
  Provider,
  Resource,
} from "@/features/settings/configure-integration";
import {
  isDeployment,
  providerName,
  readsResults,
  type IntegrationProvider,
} from "@/lib/integrations";
import { MutationError } from "./feedback";

export interface SharedJob {
  id: string;
  version: number;
  name: string;
  label: string;
  reader_app_id?: number | null;
  authorization?: string;
  provider: Provider;
  reviewer?: IntegrationProvider | null;
}
type Report =
  | { message: string }
  | { items: Resource[]; selected: string | number };

export function SharedConnection({
  job,
  path,
  csrf,
  refresh,
  disabled,
}: {
  job: SharedJob;
  path: string;
  csrf: string;
  refresh: () => void;
  disabled: boolean;
}) {
  const [panel, setPanel] = useState<"edit" | "test" | "remove">();
  const [report, setReport] = useState<Report>();
  const [failed, setFailed] = useState(false);
  const [authorizing, setAuthorizing] = useState(false);
  const mutation = useMutation(csrf, null);
  const url = path + "/" + job.id;
  const needsSha = readsResults(job.provider) && !isDeployment(job.provider);
  const busy = mutation.pending;
  const found =
    report &&
    ("message" in report || report.items.some((r) => r.id === report.selected));
  function show(next?: typeof panel) {
    mutation.reset();
    setAuthorizing(false);
    setPanel(next);
  }
  async function test(sha?: string) {
    setReport(undefined);
    setFailed(false);
    const result = await mutation.run<Report>(url + "/test", "POST", {
      expected: job.version,
      sha,
    });
    if (result) setReport(result);
    else setFailed(true);
  }
  async function save(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (authorizing || busy) return;
    const form = new FormData(event.currentTarget);
    const secret = String(form.get("secret") ?? "").trim();
    if (
      await mutation.run(url, "PUT", {
        expected: job.version,
        name: String(form.get("name")).trim(),
        secret: secret || undefined,
      })
    ) {
      setReport(undefined);
      setFailed(false);
      show();
      refresh();
    }
  }
  const appKey = job.provider === "github_actions" || !!job.reader_app_id;
  const token = (
    <label className="grid gap-1">
      {job.reader_app_id
        ? `Replacement GitHub App key for reader #${job.reader_app_id}`
        : appKey
          ? "Replacement GitHub App key"
          : "Replacement provider token"}
      {appKey ? (
        <Textarea
          name="secret"
          autoComplete="off"
          maxLength={16384}
          spellCheck={false}
        />
      ) : (
        <Input
          type="password"
          name="secret"
          autoComplete="off"
          maxLength={1024}
        />
      )}
    </label>
  );
  const cancel = (
    <Button
      type="button"
      variant="outline"
      size="sm"
      disabled={busy}
      onClick={() => show()}
    >
      Cancel
    </Button>
  );
  return (
    <li className="grid min-w-0 gap-3 p-4 text-sm">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex min-w-0 flex-1 basis-60 items-center gap-3">
          <ProviderMark provider={job.provider} />
          <div className="min-w-0 break-words">
            <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
              <strong>{job.name}</strong>
              {job.provider !== "external" && (
                <span
                  role="status"
                  className="inline-flex items-center gap-1 text-xs text-muted-foreground"
                >
                  {busy && panel === "test" ? (
                    "Testing…"
                  ) : failed ? (
                    <>
                      <AlertIcon size={14} className="text-destructive" />
                      Test failed
                    </>
                  ) : report ? (
                    found ? (
                      <>
                        <CheckCircleFillIcon
                          size={14}
                          className="text-green-600 dark:text-green-400"
                        />
                        Verified this session
                      </>
                    ) : (
                      <>
                        <AlertIcon size={14} />
                        Target not listed
                      </>
                    )
                  ) : (
                    <>
                      <DotFillIcon size={12} />
                      Not tested
                    </>
                  )}
                </span>
              )}
            </div>
            <p className="mt-1 text-muted-foreground">
              {providerName(job.provider)} · {job.label}
              {job.reviewer && ` · ${providerName(job.reviewer)} review`}
            </p>
          </div>
        </div>
        {!panel && (
          <div className="flex flex-wrap gap-2">
            {job.provider !== "external" && (
              <Button
                disabled={disabled}
                size="sm"
                variant="outline"
                aria-label={`Test ${job.name}`}
                onClick={() => {
                  show("test");
                  if (!needsSha) void test();
                }}
              >
                Test connection
              </Button>
            )}
            <Button
              disabled={disabled}
              size="sm"
              variant="outline"
              aria-label={`Edit ${job.name}`}
              onClick={() => show("edit")}
            >
              Edit
            </Button>
            <Button
              size="sm"
              variant="outline"
              aria-label={`Remove ${job.name}`}
              onClick={() => show("remove")}
            >
              Remove
            </Button>
          </div>
        )}
      </div>
      <MutationError
        error={
          mutation.conflict
            ? "This connection changed or its name is taken. Refresh and try again."
            : mutation.error
        }
      />
      {panel === "test" && (
        <div className="grid gap-3 border-t pt-3">
          {needsSha && (
            <form
              className="flex flex-wrap items-end gap-2"
              onSubmit={(e) => {
                e.preventDefault();
                void test(
                  String(new FormData(e.currentTarget).get("sha")).trim(),
                );
              }}
            >
              <label className="grid min-w-0 flex-1 gap-1">
                Commit SHA with a published result
                <Input
                  name="sha"
                  required
                  pattern="[0-9a-f]{40}"
                  maxLength={40}
                />
              </label>
              <Button type="submit" disabled={busy} size="sm">
                Check result
              </Button>
            </form>
          )}
          {report &&
            ("message" in report ? (
              <p>{report.message}</p>
            ) : (
              <Resources report={report} />
            ))}
          <div className="flex gap-2">
            {!needsSha && (
              <Button
                disabled={busy}
                size="sm"
                variant="outline"
                onClick={() => void test()}
              >
                Test again
              </Button>
            )}
            <Button
              size="sm"
              disabled={busy}
              variant="outline"
              onClick={() => show()}
            >
              Close
            </Button>
          </div>
        </div>
      )}
      {panel === "edit" && (
        <form className="grid gap-3 border-t pt-3" onSubmit={save}>
          <fieldset disabled={busy} className="grid max-w-xl gap-3">
            <label className="grid gap-1">
              Connection name
              <Input
                name="name"
                required
                maxLength={100}
                defaultValue={job.name}
              />
            </label>
            {job.authorization ? (
              <p className="text-muted-foreground">
                Manage the shared GitHub App key in Provider accounts.
              </p>
            ) : (
              <>
                {job.provider === "netlify" ? (
                  <NetlifyAccess
                    change={setAuthorizing}
                    authorize={(input) =>
                      mutation.run(path + "/netlify/oauth", "POST", input)
                    }
                  >
                    {token}
                  </NetlifyAccess>
                ) : (
                  token
                )}
                <p className="text-muted-foreground">
                  Leave the credential blank to keep it. Changes apply to every
                  attached repository. Create a new connection to change the
                  target.
                </p>
              </>
            )}
          </fieldset>
          <div className="flex gap-2">
            <Button type="submit" size="sm" disabled={busy || authorizing}>
              Save changes
            </Button>
            {cancel}
          </div>
        </form>
      )}
      {panel === "remove" && (
        <div className="grid gap-2 rounded-md bg-muted p-3">
          <p>
            All repositories will lose access. Required checks using this
            connection will block merges until their rules change.
          </p>
          <div className="flex gap-2">
            <Button
              size="sm"
              variant="destructive"
              disabled={busy}
              onClick={async () => {
                if (await mutation.run(url, "DELETE", {})) refresh();
              }}
            >
              Remove connection
            </Button>
            {cancel}
          </div>
        </div>
      )}
    </li>
  );
}

function Resources({
  report,
}: {
  report: Extract<Report, { items: Resource[] }>;
}) {
  const [query, setQuery] = useState("");
  const visible = report.items.filter((r) =>
    `${r.name} ${r.id}`.toLowerCase().includes(query.trim().toLowerCase()),
  );
  const matched = report.items.some((r) => r.id === report.selected);
  return (
    <>
      <p>
        {matched
          ? "The provider listed your configured target."
          : "The provider responded, but the configured target is missing from this page. Check its ID and permissions."}{" "}
        This test checks read access only.
      </p>
      <Input
        type="search"
        aria-label="Filter resources"
        placeholder={`Filter ${report.items.length} resources by name or ID`}
        value={query}
        onChange={(e) => setQuery(e.target.value)}
      />
      <ul
        aria-label="Provider resources"
        className="max-h-64 divide-y overflow-y-auto rounded-lg border"
      >
        {visible.map((r) => (
          <li
            className="flex flex-wrap items-center gap-2 break-all px-3 py-2"
            key={r.id}
          >
            <span>{r.name}</span>
            {r.id !== r.name && (
              <code className="text-xs text-muted-foreground">{r.id}</code>
            )}
            {report.selected === r.id && (
              <span className="ml-auto text-xs font-medium">Connected</span>
            )}
          </li>
        ))}
        {!visible.length && (
          <li className="p-3 text-muted-foreground">
            {query ? "No matching resources." : "No resources returned."}
          </li>
        )}
      </ul>
    </>
  );
}
