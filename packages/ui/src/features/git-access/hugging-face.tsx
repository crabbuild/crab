import { Field, FieldLabel } from "@/components/ui/field";
import { FieldSelect } from "@/components/ui/field-select";
import { Input } from "@/components/ui/input";
import { Button } from "@/components/ui/button";
import { Link } from "@/components/navigation/link";
import { CheckIcon, CopyIcon } from "@primer/octicons-react";
import { useId, useState } from "react";
import type { Repository } from "@/lib/api";

function shellQuote(value: string) {
  return "'" + value.replaceAll("'", "'\\''") + "'";
}

export function HuggingFaceAccess({
  repo,
  endpoint,
  revision,
}: {
  repo: Repository;
  endpoint: string;
  revision: string;
}) {
  const [kind, setKind] = useState("model");
  const [client, setClient] = useState("cli");
  const base = useId();
  const name = repo.owner + "/" + repo.name;
  const anonymous = repo.visibility === "public";
  const code =
    client === "python"
      ? [
          ...(anonymous ? [] : ["from os import environ"]),
          "from huggingface_hub import snapshot_download",
          "",
          "snapshot_download(",
          "    repo_id=" + JSON.stringify(name) + ",",
          "    repo_type=" + JSON.stringify(kind) + ",",
          "    revision=" + JSON.stringify(revision) + ",",
          "    endpoint=" + JSON.stringify(endpoint) + ",",
          anonymous ? "    token=False," : '    token=environ["HF_TOKEN"],',
          ")",
        ].join("\n")
      : [
          "HF_ENDPOINT=" + shellQuote(endpoint) + " \\",
          (anonymous
            ? "HF_HUB_DISABLE_IMPLICIT_TOKEN=1"
            : 'HF_TOKEN="${HF_TOKEN:?Set HF_TOKEN to a Crab token}"') + " \\",
          "hf download " + shellQuote(name) + " \\",
          "  --repo-type " + kind + " \\",
          "  --revision " + shellQuote(revision),
        ].join("\n");
  const pin = /^[0-9a-f]{40}$/i.test(revision)
    ? revision.slice(0, 10)
    : revision;

  return (
    <div className="flex min-w-0 flex-col gap-4 p-4">
      <Field className="gap-1.5">
        <FieldLabel htmlFor={base + "-hub"} className="text-xs">
          Hub endpoint
        </FieldLabel>
        <div className="flex items-center gap-1.5">
          <Input
            id={base + "-hub"}
            readOnly
            value={endpoint}
            className="min-w-0 flex-1 font-mono! text-xs"
            onFocus={(event) => event.currentTarget.select()}
          />
          <CopyValue label="endpoint" value={endpoint} />
        </div>
      </Field>
      <div className="grid min-w-0 grid-cols-2 gap-3">
        <Field className="min-w-0 gap-1.5">
          <FieldLabel htmlFor={base + "-kind"} className="text-xs">
            Repository type
          </FieldLabel>
          <FieldSelect
            id={base + "-kind"}
            value={kind}
            options={[
              { value: "model", label: "Model" },
              { value: "dataset", label: "Dataset" },
            ]}
            onValueChange={setKind}
          />
        </Field>
        <Field className="min-w-0 gap-1.5">
          <FieldLabel htmlFor={base + "-client"} className="text-xs">
            Download with
          </FieldLabel>
          <FieldSelect
            id={base + "-client"}
            value={client}
            options={[
              { value: "cli", label: "Hub CLI" },
              { value: "python", label: "Python" },
            ]}
            onValueChange={setClient}
          />
        </Field>
      </div>
      <div className="min-w-0 overflow-hidden rounded-md border bg-muted/40">
        <div className="flex min-w-0 items-center justify-between gap-2 border-b px-2.5 py-1">
          <span className="min-w-0 truncate text-xs text-muted-foreground">
            Revision{" "}
            <code className="font-mono text-foreground" title={revision}>
              {pin}
            </code>
          </span>
          <CopyValue key={code} label="download example" value={code} />
        </div>
        <pre
          aria-label="Hugging Face download example"
          className="m-0 wrap-anywhere whitespace-pre-wrap p-2.5 font-mono text-xs leading-relaxed"
        >
          <code>{code}</code>
        </pre>
      </div>
      <p className="m-0 text-xs leading-relaxed text-muted-foreground">
        Install <code className="font-mono">huggingface_hub</code> to run this
        example.{" "}
        {!anonymous && (
          <>
            Set <code className="font-mono">HF_TOKEN</code> to a Crab{" "}
            <Link
              href="/-/settings/tokens"
              className="underline underline-offset-2"
            >
              personal access token
            </Link>{" "}
            with the <code className="font-mono">repo</code> scope.
          </>
        )}
      </p>
    </div>
  );
}

function CopyValue({ label, value }: { label: string; value: string }) {
  const [status, setStatus] = useState<"idle" | "copied" | "failed">("idle");
  return (
    <>
      <Button
        variant="outline"
        size="icon-sm"
        className="shrink-0"
        aria-label={status === "copied" ? "Copied " + label : "Copy " + label}
        title={status === "copied" ? "Copied " + label : "Copy " + label}
        onClick={async () => {
          try {
            await navigator.clipboard.writeText(value);
            setStatus("copied");
          } catch {
            setStatus("failed");
          }
        }}
      >
        {status === "copied" ? (
          <CheckIcon aria-hidden="true" />
        ) : (
          <CopyIcon aria-hidden="true" />
        )}
      </Button>
      <span className="sr-only" role="status">
        {status === "copied" && "Copied " + label + "."}
      </span>
      {status === "failed" && (
        <span className="text-xs text-destructive" role="status">
          Select the {label} and copy it manually.
        </span>
      )}
    </>
  );
}
