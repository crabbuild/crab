import { DiscussionWatch } from "@/features/notifications/preferences";
import { DiscussionProjects } from "@/features/projects/discussion";
import { useId, useRef, useState, type ReactNode } from "react";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { FieldError } from "@/components/ui/field";
import {
  Popover,
  PopoverContent,
  PopoverHeader,
  PopoverTitle,
  PopoverTrigger,
} from "@/components/ui/popover";
import { PeopleIcon, TagIcon, XIcon } from "@primer/octicons-react";
import { SettingsIcon } from "lucide-react";
import type { RepositoryAssignee } from "@/lib/contracts";
import {
  endpoint,
  useRequest,
  type Repository,
  type RepositoryLabel,
} from "@/lib/api";
import { Author } from "./author";
import { UserAvatar } from "@/components/ui/user-avatar";
import { LinkedWork } from "./links";
import { MilestonePicker } from "@/features/milestones/picker";
import { LabelBadges, LabelPicker } from "@/features/labels/selection";
import { useMutation } from "@/components/discussion/mutations";
import { Result } from "@/components/request/result";

interface AssigneeCatalog {
  items: RepositoryAssignee[];
  can_manage: boolean;
}

export function AssigneeAvatars({
  assignees = [],
}: {
  assignees?: RepositoryAssignee[];
}) {
  if (!assignees.length) return null;
  return (
    <span
      className="assignee-avatars"
      role="img"
      aria-label={`Assigned to ${assignees.map((assignee) => assignee.name).join(", ")}`}
    >
      {assignees.map((assignee) => (
        <span
          className="assignee-avatar overflow-hidden p-0"
          key={assignee.id}
          title={assignee.name}
          aria-hidden="true"
        >
          <UserAvatar
            name={assignee.profile?.handle || assignee.name}
            avatar={assignee.profile?.avatar}
            size={20}
            className="border-0"
          />
        </span>
      ))}
    </span>
  );
}

function AssigneePicker({
  repo,
  assignees: assigned = [],
  version,
  path,
  csrf,
  onSaved,
}: {
  repo: Repository;
  assignees?: RepositoryAssignee[];
  version: number;
  path: string;
  csrf: string;
  onSaved: () => void;
}) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [editingVersion, setEditingVersion] = useState(version);
  const [selected, setSelected] = useState<string[]>([]);
  const search = useRef<HTMLInputElement>(null);
  const prefix = useId();
  const catalog = useRequest<AssigneeCatalog>(
    open ? endpoint(repo, "assignees") : null,
  );
  const mutation = useMutation(csrf, repo);
  function changeOpen(next: boolean) {
    if (next) {
      setSelected(assigned.map((assignee) => assignee.id));
      setEditingVersion(version);
      setQuery("");
      mutation.reset();
    }
    setOpen(next);
  }
  return (
    <div className="assignee-picker w-full">
      <Popover open={open} onOpenChange={changeOpen}>
        <PopoverTrigger asChild>
          <Button
            variant="ghost"
            size="lg"
            className="w-full justify-between"
            aria-label="Edit assignees"
            disabled={mutation.pending}
          >
            <span className="inline-flex items-center gap-2">
              <PeopleIcon
                className="text-muted-foreground"
                aria-hidden="true"
              />
              Assignees
            </span>
            <SettingsIcon data-icon="inline-end" />
          </Button>
        </PopoverTrigger>
        <PopoverContent
          align="end"
          className="assignee-picker assignee-picker-content w-80 max-w-[calc(100vw-2rem)] gap-0 p-0"
          aria-label="Assign people"
          inert={!open}
          onOpenAutoFocus={(event) => {
            event.preventDefault();
            search.current?.focus();
          }}
        >
          <PopoverHeader className="flex-row items-center justify-between border-b p-3">
            <PopoverTitle>Assign people</PopoverTitle>
            <Button
              variant="ghost"
              size="icon-xs"
              aria-label="Close assignee picker"
              onClick={() => setOpen(false)}
            >
              <XIcon />
            </Button>
          </PopoverHeader>
          <div className="p-2">
            <Input
              ref={search}
              aria-label="Filter assignees"
              placeholder="Find people…"
              value={query}
              onChange={(event) => setQuery(event.target.value)}
            />
          </div>
          <Result state={catalog} timingLabel="Assignees">
            {(data) => {
              const available = new Set(data.items.map((person) => person.id));
              // Keep historical selections removable. Missing candidates cannot
              // be added again, and never acquire eligibility through attribution.
              const choices = [
                ...assigned.filter((person) => !available.has(person.id)),
                ...data.items,
              ];
              const needle = query.trim().toLowerCase();
              const filtered = choices.filter((person) =>
                `${person.name} ${person.profile?.handle ?? ""}`
                  .toLowerCase()
                  .includes(needle),
              );
              return (
                <>
                  <fieldset
                    className="max-h-64 overflow-y-auto px-2 pb-2"
                    disabled={mutation.pending || !data.can_manage}
                  >
                    <legend className="sr-only">Repository members</legend>
                    {filtered.map((person) => {
                      const checked = selected.includes(person.id);
                      const unavailable = !available.has(person.id);
                      const id = `${prefix}-${person.id}`;
                      return (
                        <label
                          key={person.id}
                          htmlFor={id}
                          className="flex min-h-10 cursor-pointer items-center gap-2 rounded-md p-2 hover:bg-accent"
                        >
                          <Checkbox
                            id={id}
                            checked={checked}
                            disabled={
                              mutation.pending ||
                              !data.can_manage ||
                              (!checked &&
                                (unavailable || selected.length >= 10))
                            }
                            onCheckedChange={(value) =>
                              setSelected((current) =>
                                value === true
                                  ? [...current, person.id]
                                  : current.filter((id) => id !== person.id),
                              )
                            }
                          />
                          <span
                            className="assignee-avatar overflow-hidden p-0"
                            aria-hidden="true"
                          >
                            <UserAvatar
                              name={person.profile?.handle || person.name}
                              avatar={person.profile?.avatar}
                              size={20}
                              className="border-0"
                            />
                          </span>
                          <span className="min-w-0">
                            <span className="assignee-choice-name block truncate">
                              {person.profile?.handle ?? person.name}
                            </span>
                            {person.profile && (
                              <span className="block truncate text-muted-foreground">
                                {person.name}
                              </span>
                            )}
                            {unavailable && (
                              <span className="block text-muted-foreground">
                                Unavailable for new assignments
                              </span>
                            )}
                          </span>
                        </label>
                      );
                    })}
                    {filtered.length === 0 && (
                      <p className="p-2 text-muted-foreground" role="status">
                        No people match your search.
                      </p>
                    )}
                  </fieldset>
                  {mutation.error && (
                    <FieldError className="mx-3 mb-3">
                      {mutation.error}
                    </FieldError>
                  )}
                  <div className="flex items-center justify-between gap-2 border-t p-3">
                    <span className="text-muted-foreground">
                      {selected.length} of 10 selected
                    </span>
                    <Button
                      size="sm"
                      disabled={
                        mutation.pending ||
                        !data.can_manage ||
                        selected.length > 10
                      }
                      onClick={async () => {
                        const saved = await mutation.run(
                          endpoint(repo, path),
                          "PATCH",
                          { version: editingVersion, assignee_ids: selected },
                        );
                        if (saved) {
                          setOpen(false);
                          onSaved();
                        }
                      }}
                    >
                      {mutation.pending ? "Saving…" : "Apply assignees"}
                    </Button>
                  </div>
                </>
              );
            }}
          </Result>
        </PopoverContent>
      </Popover>
    </div>
  );
}

type FieldProps = {
  repo: Repository;
  assignees?: RepositoryAssignee[];
  labels?: RepositoryLabel[];
  canAssign?: boolean;
  canLabel?: boolean;
  version: number;
  path: string;
  csrf: string;
  onSaved: () => void;
};

export function DiscussionFields({
  repo,
  assignees = [],
  labels = [],
  canAssign = false,
  canLabel = false,
  version,
  path,
  csrf,
  onSaved,
}: FieldProps) {
  return (
    <>
      <section className="metadata-section">
        <header>
          {canAssign ? (
            <AssigneePicker
              repo={repo}
              assignees={assignees}
              version={version}
              path={path}
              csrf={csrf}
              onSaved={onSaved}
            />
          ) : (
            <strong className="inline-flex items-center gap-2">
              <PeopleIcon
                size={16}
                className="shrink-0 text-muted-foreground"
                aria-hidden="true"
              />
              Assignees
            </strong>
          )}
        </header>
        {assignees.length ? (
          <ul className="metadata-assignees">
            {assignees.map((assignee) => (
              <li key={assignee.id}>
                <span
                  className="assignee-avatar overflow-hidden p-0"
                  aria-hidden="true"
                >
                  <UserAvatar
                    name={assignee.profile?.handle || assignee.name}
                    avatar={assignee.profile?.avatar}
                    size={20}
                    className="border-0"
                  />
                </span>
                <Author author={assignee} />
              </li>
            ))}
          </ul>
        ) : (
          <p className="muted">No one assigned</p>
        )}
      </section>
      <section className="metadata-section">
        <header>
          {canLabel ? (
            <LabelPicker
              repo={repo}
              labels={labels}
              version={version}
              path={path}
              csrf={csrf}
              onSaved={onSaved}
            />
          ) : (
            <strong className="inline-flex items-center gap-2">
              <TagIcon
                size={16}
                className="shrink-0 text-muted-foreground"
                aria-hidden="true"
              />
              Labels
            </strong>
          )}
        </header>
        {labels.length ? (
          <LabelBadges labels={labels} />
        ) : (
          <p className="muted">None yet</p>
        )}
      </section>
    </>
  );
}

export function DiscussionMetadata({
  children,
  allowIssueClosure,
  reviewers,
  ...fields
}: FieldProps & {
  children?: ReactNode;
  allowIssueClosure?: boolean;
  reviewers?: ReactNode;
}) {
  const { repo, path, version, csrf, onSaved } = fields;
  return (
    <aside
      className="discussion-metadata discussion-detail-metadata"
      aria-label="Metadata"
    >
      {reviewers}
      <DiscussionFields {...fields} />
      {!repo.public_read_only && (
        <>
          <MilestonePicker
            version={version}
            repo={repo}
            path={path}
            csrf={csrf}
            onSaved={onSaved}
          />
          <DiscussionProjects repo={repo} path={path} />
          <LinkedWork
            key={`links:${version}`}
            repo={repo}
            path={path}
            csrf={csrf}
            onSaved={onSaved}
            allowIssueClosure={allowIssueClosure}
          />
          {csrf && <DiscussionWatch repo={repo} csrf={csrf} subject={path} />}
        </>
      )}
      {children}
    </aside>
  );
}
