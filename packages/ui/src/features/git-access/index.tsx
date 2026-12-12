import { useRequestLifetime, isStaleRequest } from "@/lib/request-lifetime";
import { Disclosure } from "@/components/ui/collapsible";
import { Field, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { FieldSelect } from "@/components/ui/field-select";
import {
  Popover,
  PopoverContent,
  PopoverHeader,
  PopoverTitle,
  PopoverTrigger,
} from "@/components/ui/popover";
import { Separator } from "@/components/ui/separator";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { HuggingFaceAccess } from "./hugging-face";
import { useId, useState } from "react";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import {
  CheckIcon,
  CodeIcon,
  CopyIcon,
  DownloadIcon,
  KeyIcon,
  TriangleDownIcon,
} from "@primer/octicons-react";
import type { Icon } from "@primer/octicons-react";
import type { Session } from "@/lib/contracts";
import type { Repository } from "@/lib/api";

interface GitToken {
  username: string;
  token: string;
  expires_in: number;
  owner: string;
  repository: string;
  access: "read" | "write";
}

export function GitAccess({
  session,
  repositories,
  onOpenChange,
}: {
  session: Session;
  repositories: Repository[];
  onOpenChange: (open: boolean) => void;
}) {
  const [token, setToken] = useState<GitToken>();
  const [selected, setSelected] = useState("");
  const [access, setAccess] = useState<"read" | "write">("read");
  const [closeRelatedIssues, setCloseRelatedIssues] = useState(false);
  const [pending, setPending] = useState(false);
  const [message, setMessage] = useState<string>();
  const credentialKey =
    `credential.${window.location.origin}.useHttpPath`.replaceAll("'", "'\\''");
  const repository = repositories.find(
    (repo) => `${repo.owner}/${repo.name}` === selected,
  );
  const requestedAccess =
    repository?.access === "write" && !repository.archived ? access : "read";
  const canCloseRelatedIssues =
    requestedAccess === "write" && !!repository?.organization_id;
  const capture = useRequestLifetime({
    scope: JSON.stringify([selected, requestedAccess, closeRelatedIssues]),
    route: true,
    reset: () => {
      setPending(false);
      setToken(undefined);
      setMessage(undefined);
    },
  });
  async function change(method: "POST" | "DELETE") {
    const lifetime = capture();
    if (method === "POST" && !repository) return;
    setPending(true);
    setToken(undefined);
    setMessage(undefined);
    try {
      const response = await lifetime.fetch("/api/git-token", {
        method,
        headers: {
          "X-CSRF-Token": session.csrf ?? "",
          "Content-Type": "application/json",
        },
        body:
          method === "POST" && repository
            ? JSON.stringify({
                owner: repository.owner,
                repository: repository.name,
                access: requestedAccess,
                ...(canCloseRelatedIssues && closeRelatedIssues
                  ? { close_related_issues: true }
                  : {}),
              })
            : undefined,
      });
      if (!response.ok)
        throw new Error("Could not update Git access. Reload and try again.");
      const issued =
        method === "POST"
          ? ((await lifetime.read(() => response.json())) as GitToken)
          : undefined;
      lifetime.check();
      setToken(issued);
      if (method === "DELETE")
        setMessage("Tokens from this sign-in have been revoked.");
    } catch (error) {
      if (isStaleRequest(error) || !lifetime.current()) return;
      setMessage(
        error instanceof Error ? error.message : "Could not update Git access",
      );
    } finally {
      if (lifetime.current()) setPending(false);
    }
  }
  return (
    <Disclosure
      className="git-access"
      onOpenChange={(open) => onOpenChange(open)}
      summaryLabel="Git access"
      indicator={false}
      summary={
        <>
          <KeyIcon className="git-access-icon" aria-hidden="true" />
          <span className="git-access-label">Git access</span>
        </>
      }
    >
      <div className="panel git-popover">
        <h2>Git access token</h2>
        <p>
          Use <code>crab</code> as your Git username and this token as the
          password. It grants the selected access to one repository and expires
          when this sign-in expires or you sign out.
        </p>
        <p>Save it in your Git credential manager. It is shown only here.</p>
        <Disclosure
          className="credential-setup"
          summary={<>Credential manager setup</>}
        >
          <p>Run once to keep this server’s repository tokens separate:</p>
          <code>git config --global '{credentialKey}' true</code>
        </Disclosure>
        <label htmlFor="git-token-repository">Repository</label>
        <FieldSelect
          id="git-token-repository"
          value={selected}
          disabled={pending}
          onValueChange={(nextValue) => {
            setSelected(nextValue);
            setAccess("read");
            setCloseRelatedIssues(false);
            setToken(undefined);
            setMessage(undefined);
          }}
          options={[
            { value: "", label: "Choose a repository" },
            ...repositories.map((repo) => {
              const name = `${repo.owner}/${repo.name}`;
              return { value: name, label: name };
            }),
          ]}
        />
        <label htmlFor="git-token-access">Access</label>
        <FieldSelect
          id="git-token-access"
          value={requestedAccess}
          disabled={pending || !repository}
          onValueChange={(nextValue) => {
            setAccess(nextValue === "write" ? "write" : "read");
            setCloseRelatedIssues(false);
            setToken(undefined);
            setMessage(undefined);
          }}
          options={[
            { value: "read", label: "Read (clone and fetch)" },
            ...(repository?.access === "write" && !repository.archived
              ? [{ value: "write", label: "Read and write (push)" }]
              : []),
          ]}
        />
        {canCloseRelatedIssues && (
          <label
            htmlFor="git-token-close-related-issues"
            className="flex items-start gap-2"
          >
            <Checkbox
              id="git-token-close-related-issues"
              checked={closeRelatedIssues}
              disabled={pending}
              onCheckedChange={(checked) => {
                setCloseRelatedIssues(checked === true);
                setToken(undefined);
                setMessage(undefined);
              }}
            />
            <span>
              Allow commit messages to close issues in this organization where
              you have write access
            </span>
          </label>
        )}
        {repositories.length === 0 && (
          <p>No repositories available for a token.</p>
        )}
        {token && (
          <>
            <label htmlFor="git-token">
              {token.access === "write" ? "Write" : "Read"} token for{" "}
              {token.owner}/{token.repository} · expires in about{" "}
              {Math.ceil(token.expires_in / 60)} minutes
            </label>
            <Input
              id="git-token"
              readOnly
              type="password"
              value={token.token}
              onFocus={(event) => event.currentTarget.select()}
              autoComplete="off"
            />
            <Button
              variant="outline"
              onClick={async () => {
                try {
                  await navigator.clipboard.writeText(token.token);
                  setMessage("Token copied.");
                } catch {
                  setMessage(
                    "Clipboard unavailable. Select the token field and copy it manually.",
                  );
                }
              }}
            >
              Copy token
            </Button>
          </>
        )}
        <div className="git-actions">
          <Button
            variant="default"
            disabled={pending || !repository}
            onClick={() => change("POST")}
          >
            {pending ? "Updating…" : "Generate token"}
          </Button>
          <Button
            variant="outline"
            disabled={pending}
            onClick={() => change("DELETE")}
          >
            Revoke tokens
          </Button>
        </div>
        {message && <p role="status">{message}</p>}
      </div>
    </Disclosure>
  );
}

export function CloneMenu({
  repo,
  revision,
  compact = false,
  icon: CompactIcon = CodeIcon,
  label = "Code",
}: {
  repo: Repository;
  revision: string;
  compact?: boolean;
  icon?: Icon;
  label?: string;
}) {
  const url = `${window.location.origin}/git/${encodeURIComponent(repo.owner)}/${encodeURIComponent(repo.name)}.git`;
  const archive = `/api/repos/${encodeURIComponent(repo.owner)}/${encodeURIComponent(repo.name)}/archive?${new URLSearchParams({ rev: revision })}`;
  const [open, setOpen] = useState(false);
  const [copied, setCopied] = useState(false);
  const [error, setError] = useState(false);
  const titleId = useId();
  const urlId = useId();
  const hubEndpoint = repo.huggingface_endpoint;
  const git = (
    <>
      <div className="flex flex-col gap-3 p-4">
        <Field className="gap-1.5">
          <FieldLabel htmlFor={urlId} className="text-xs text-muted-foreground">
            Repository URL
          </FieldLabel>
          <div className="flex items-center gap-1.5">
            <Input
              id={urlId}
              readOnly
              value={url}
              className="min-w-0 flex-1 font-mono! text-xs"
              onFocus={(event) => event.currentTarget.select()}
            />
            <Button
              variant="outline"
              size="icon"
              aria-label={copied ? "Copied" : "Copy URL"}
              title={copied ? "Copied" : "Copy URL"}
              onClick={async () => {
                try {
                  await navigator.clipboard.writeText(url);
                  setCopied(true);
                  setError(false);
                } catch {
                  setError(true);
                }
              }}
            >
              {copied ? (
                <CheckIcon aria-hidden="true" />
              ) : (
                <CopyIcon aria-hidden="true" />
              )}
            </Button>
          </div>
        </Field>
        {error && (
          <p className="m-0 text-xs text-destructive" role="status">
            Select the URL field and copy it manually.
          </p>
        )}
        <div className="flex flex-col gap-1.5 text-xs leading-relaxed text-muted-foreground">
          <p className="m-0">
            Run <code className="font-mono text-foreground">git clone</code>{" "}
            with this URL.{" "}
            {repo.visibility === "public"
              ? "Public Git history can be cloned without signing in. Git LFS transfers require repository access."
              : "For team deployments, generate a token under Git access and use it when Git prompts for a password."}
          </p>
          <p className="m-0">
            Push requires write access. Non-fast-forward updates are rejected.
          </p>
        </div>
      </div>
      <Separator />
      <div className="p-1.5">
        <Button asChild variant="ghost" className="w-full justify-start">
          <a href={archive}>
            <DownloadIcon data-icon="inline-start" aria-hidden="true" />
            Download ZIP
          </a>
        </Button>
      </div>
    </>
  );
  return (
    <Popover
      open={open}
      onOpenChange={(next) => {
        setOpen(next);
        if (!next) {
          setCopied(false);
          setError(false);
        }
      }}
    >
      <PopoverTrigger asChild>
        {compact ? (
          <Button
            variant="outline"
            size="icon"
            aria-label={label}
            title={label}
          >
            <CompactIcon aria-hidden="true" />
          </Button>
        ) : (
          <Button variant="default">
            <CodeIcon data-icon="inline-start" aria-hidden="true" />
            {label}
            <TriangleDownIcon data-icon="inline-end" aria-hidden="true" />
          </Button>
        )}
      </PopoverTrigger>
      <PopoverContent
        align="end"
        collisionPadding={16}
        aria-labelledby={titleId}
        className="max-h-(--radix-popover-content-available-height) w-88 max-w-[calc(100vw-2rem)] gap-0 overflow-x-hidden overflow-y-auto overscroll-contain p-0"
      >
        <PopoverHeader className="px-4 pt-4">
          <PopoverTitle id={titleId} className="font-semibold">
            {hubEndpoint ? "Repository access" : "Clone with HTTP"}
          </PopoverTitle>
        </PopoverHeader>
        {hubEndpoint ? (
          <Tabs defaultValue="git" className="gap-0">
            <TabsList
              variant="line"
              aria-label="Client"
              className="mx-4 mt-2 h-9 w-auto justify-start self-start"
            >
              <TabsTrigger value="git">Git</TabsTrigger>
              <TabsTrigger value="hub">Hugging Face</TabsTrigger>
            </TabsList>
            <TabsContent value="git">{git}</TabsContent>
            <TabsContent value="hub">
              <HuggingFaceAccess
                repo={repo}
                endpoint={hubEndpoint}
                revision={revision}
              />
            </TabsContent>
          </Tabs>
        ) : (
          git
        )}
      </PopoverContent>
    </Popover>
  );
}
