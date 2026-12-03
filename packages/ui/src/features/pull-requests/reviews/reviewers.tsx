import { useId, useRef, useState } from "react";
import {
  ClockIcon,
  CodeReviewIcon,
  CheckCircleFillIcon,
  PeopleIcon,
  XCircleFillIcon,
} from "@primer/octicons-react";
import { RotateCwIcon, SettingsIcon, XIcon } from "lucide-react";
import { Author, type DiscussionAuthor } from "@/components/discussion/author";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import { cn } from "@/lib/utils";
import { Link } from "@/components/navigation/link";
import { repoHref } from "@/lib/repository-route";
import type { ReviewState } from "@/components/discussion/conversation/model";
import { Field, FieldError, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import {
  Popover,
  PopoverContent,
  PopoverHeader,
  PopoverTitle,
  PopoverTrigger,
} from "@/components/ui/popover";
import type { RepositoryAssignee } from "@/lib/contracts";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import { useMutation } from "@/components/discussion/mutations";
import { Result } from "@/components/request/result";

interface ReviewSummary {
  number: number;
  state: ReviewState | "dismissed";
  commit_oid: string;
  current: boolean | null;
}
interface Reviewer {
  id: string;
  reviewer: DiscussionAuthor;
  candidate_id: string | null;
  request: {
    id: string;
    requested_by: DiscussionAuthor;
    code_owner?: boolean;
    state:
      | { kind: "requested" | "cancelled" }
      | { kind: "fulfilled"; review: number };
  } | null;
  review: ReviewSummary | null;
  decision: ReviewSummary | null;
  merge_eligible: boolean | null;
}
interface Page {
  items: Reviewer[];
  teams: {
    id: string;
    name: string | null;
    state: NonNullable<Reviewer["request"]>["state"] | null;
    can_request: boolean;
    code_owner?: boolean;
  }[];
  next: string | null;
  version: number;
  can_manage: boolean;
  candidates: RepositoryAssignee[];
}
type Change =
  | { kind: "request"; actor_id: string }
  | { kind: "cancel"; id: string }
  | { kind: "request_team" | "cancel_team"; team_id: string };

export function Reviewers({
  repo,
  pull,
  csrf,
  onSaved,
  revision,
}: {
  repo: Repository;
  pull: number;
  csrf: string;
  onSaved: () => void;
  revision: string;
}) {
  const [after, setAfter] = useState<string>();
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [selected, setSelected] = useState<string>();
  const searchId = useId();
  const search = useRef<HTMLInputElement>(null);
  const resource = useRequest<Page>(
    endpoint(repo, `pulls/${pull}/reviewers`, { after }),
    repo.id,
    undefined,
    { revision },
  );
  const mutation = useMutation(csrf, repo);
  async function save(version: number, change: Change) {
    const saved = await mutation.run(
      endpoint(repo, `pulls/${pull}/review-requests`),
      "PUT",
      { version, change },
    );
    if (saved) {
      setOpen(false);
      setSelected(undefined);
      onSaved();
    }
  }
  return (
    <Result state={resource} timingLabel="Reviewers">
      {(page) => {
        const reviewers = page.items;
        const teams = page.teams.filter((team) => team.state);
        const canManage = page.can_manage && !repo.archived;
        const disabled = mutation.pending || mutation.conflict;
        const needle = query.trim().toLowerCase();
        const choices = page.candidates.filter((candidate) =>
          `${candidate.name} ${candidate.profile?.handle ?? ""}`
            .toLowerCase()
            .includes(needle),
        );
        const teamChoices = page.teams.filter(
          (team) =>
            team.can_request &&
            team.state?.kind !== "requested" &&
            team.name?.toLowerCase().includes(needle),
        );
        return (
          <section
            className="reviewers metadata-section"
            aria-label="Reviewers"
          >
            <header>
              {!canManage && (
                <strong className="inline-flex items-center gap-2">
                  <CodeReviewIcon
                    size={16}
                    className="shrink-0 text-muted-foreground"
                    aria-hidden="true"
                  />
                  Reviewers
                </strong>
              )}
              {canManage && (
                <Popover
                  open={open}
                  onOpenChange={(value) => {
                    setOpen(value);
                    if (value) setQuery("");
                  }}
                >
                  <PopoverTrigger asChild>
                    <Button
                      variant="ghost"
                      size="lg"
                      className="w-full justify-between"
                      aria-label="Request reviewers"
                      disabled={disabled}
                    >
                      <span className="inline-flex items-center gap-2">
                        <CodeReviewIcon
                          className="text-muted-foreground"
                          aria-hidden="true"
                        />
                        Reviewers
                      </span>
                      <SettingsIcon data-icon="inline-end" />
                    </Button>
                  </PopoverTrigger>
                  {open && (
                    <PopoverContent
                      align="end"
                      aria-label="Request reviewers"
                      onOpenAutoFocus={(event) => {
                        event.preventDefault();
                        search.current?.focus();
                      }}
                      className="w-80 max-w-[calc(100vw-2rem)]"
                    >
                      <PopoverHeader className="flex-row items-center justify-between">
                        <PopoverTitle>Request reviewers</PopoverTitle>
                        <Button
                          variant="ghost"
                          size="icon-xs"
                          aria-label="Close reviewer picker"
                          onClick={() => setOpen(false)}
                        >
                          <XIcon />
                        </Button>
                      </PopoverHeader>
                      <Field>
                        <FieldLabel className="sr-only" htmlFor={searchId}>
                          Find a reviewer
                        </FieldLabel>
                        <Input
                          ref={search}
                          id={searchId}
                          placeholder={
                            page.teams.length
                              ? "Find people or teams…"
                              : "Find people…"
                          }
                          value={query}
                          onChange={(event) => setQuery(event.target.value)}
                        />
                      </Field>
                      <div className="flex max-h-64 flex-col overflow-y-auto">
                        {choices.map((candidate) => (
                          <Button
                            key={candidate.id}
                            variant={
                              selected === candidate.id ? "secondary" : "ghost"
                            }
                            className="h-auto min-h-10 justify-start"
                            aria-label={`Request review from ${candidate.profile?.handle ?? candidate.name}`}
                            disabled={disabled}
                            onClick={() => {
                              setSelected(candidate.id);
                              void save(page.version, {
                                kind: "request",
                                actor_id: candidate.id,
                              });
                            }}
                          >
                            <span className="flex min-w-0 flex-col items-start">
                              <span className="max-w-full truncate">
                                {candidate.profile?.handle ?? candidate.name}
                              </span>
                              {candidate.profile && (
                                <span className="max-w-full truncate text-muted-foreground">
                                  {candidate.name}
                                </span>
                              )}
                            </span>
                          </Button>
                        ))}
                        {teamChoices.map((team) => (
                          <Button
                            key={team.id}
                            variant="ghost"
                            className="h-auto min-h-10 justify-start"
                            aria-label={`Request review from team ${team.name}`}
                            disabled={disabled}
                            onClick={() =>
                              save(page.version, {
                                kind: "request_team",
                                team_id: team.id,
                              })
                            }
                          >
                            <PeopleIcon aria-hidden="true" />
                            <span className="truncate">{team.name}</span>
                          </Button>
                        ))}
                        {!choices.length && !teamChoices.length && (
                          <p
                            className="p-2 text-muted-foreground"
                            role="status"
                          >
                            {page.teams.length
                              ? "No available reviewers match your search."
                              : page.candidates.length
                                ? "No people match your search."
                                : "No other repository members are available to review."}
                          </p>
                        )}
                      </div>
                      {mutation.error && (
                        <FieldError>{mutation.error}</FieldError>
                      )}
                      {mutation.conflict && (
                        <Button
                          variant="outline"
                          size="sm"
                          onClick={() => {
                            resource.retry();
                            mutation.reset();
                          }}
                        >
                          Reload review requests
                        </Button>
                      )}
                    </PopoverContent>
                  )}
                </Popover>
              )}
            </header>
            {reviewers.length || teams.length ? (
              <ul className="m-0 flex list-none flex-col gap-3 py-0">
                {teams.map((team) => {
                  const name = team.name ?? "Deleted team";
                  return (
                    <li key={team.id} className="flex items-start gap-2">
                      <PeopleIcon
                        aria-hidden="true"
                        className="mt-0.5 shrink-0"
                      />
                      <div className="flex min-w-0 flex-1 flex-col gap-1 wrap-anywhere">
                        <strong>{name}</strong>
                        {team.state?.kind === "fulfilled" ? (
                          <Link
                            href={`${repoHref(repo, { view: "pulls", pull: String(pull) })}#pullrequestreview-${team.state.review}`}
                          >
                            {team.code_owner
                              ? "Code owner review submitted"
                              : "Team review submitted"}
                          </Link>
                        ) : (
                          <p className="m-0 text-muted-foreground">
                            {team.code_owner
                              ? "Team code owner review requested"
                              : "Team review requested"}
                          </p>
                        )}
                      </div>
                      {canManage && (
                        <Button
                          size="icon-xs"
                          variant="ghost"
                          disabled={disabled}
                          aria-label={`${team.state?.kind === "fulfilled" ? "Remove reviewed team" : "Cancel review request for team"} ${name}`}
                          onClick={() =>
                            save(page.version, {
                              kind: "cancel_team",
                              team_id: team.id,
                            })
                          }
                        >
                          <XIcon />
                        </Button>
                      )}
                    </li>
                  );
                })}
                {reviewers.map((reviewer) => {
                  const candidateId = reviewer.candidate_id;
                  const request = reviewer.request;
                  const summary = reviewer.decision ?? reviewer.review;
                  const requested = request?.state.kind === "requested";
                  const name =
                    reviewer.reviewer.profile?.handle ?? reviewer.reviewer.name;
                  const eligible = reviewer.merge_eligible;
                  const approval =
                    summary?.current && summary.state === "approved";
                  const acceptedApproval = approval && eligible !== false;
                  const changes =
                    summary?.state === "changes_requested" &&
                    (eligible === true ||
                      (eligible !== false && summary.current));
                  const Icon = acceptedApproval
                    ? CheckCircleFillIcon
                    : changes
                      ? XCircleFillIcon
                      : summary
                        ? CodeReviewIcon
                        : ClockIcon;
                  return (
                    <li key={reviewer.id} className="flex items-start gap-2">
                      <Icon
                        aria-hidden="true"
                        className={cn(
                          "mt-0.5 shrink-0",
                          acceptedApproval
                            ? "text-success"
                            : changes
                              ? "text-destructive"
                              : "text-muted-foreground",
                        )}
                      />
                      <div className="flex min-w-0 flex-1 flex-col gap-1 wrap-anywhere">
                        <strong>
                          <Author author={reviewer.reviewer} />
                        </strong>
                        {summary && (
                          <div className="flex flex-wrap gap-1">
                            <Badge
                              asChild
                              variant={
                                acceptedApproval
                                  ? "success"
                                  : changes
                                    ? "destructive"
                                    : "secondary"
                              }
                            >
                              <Link
                                href={`${repoHref(repo, { view: "pulls", pull: String(pull) })}#pullrequestreview-${summary.number}`}
                                aria-label={`Open review #${summary.number} by ${name}`}
                              >
                                {summary.state === "approved"
                                  ? "Approved"
                                  : summary.state === "changes_requested"
                                    ? "Changes requested"
                                    : summary.state === "dismissed"
                                      ? "Dismissed"
                                      : "Commented"}
                              </Link>
                            </Badge>
                            {eligible === false && (
                              <Badge variant="outline">
                                Write access required
                              </Badge>
                            )}
                            {eligible === true && approval && (
                              <Badge variant="outline">Eligible approval</Badge>
                            )}
                            {summary.current === false && (
                              <Badge variant="outline">
                                {changes
                                  ? "Earlier commit · still active"
                                  : "Outdated review"}
                              </Badge>
                            )}
                            {summary.current === null && (
                              <Badge variant="outline">Head unavailable</Badge>
                            )}
                          </div>
                        )}
                        {requested && (
                          <p className="m-0 text-muted-foreground">
                            {request.code_owner ? (
                              "Code owner review requested"
                            ) : (
                              <>
                                Review requested by{" "}
                                <Author author={request.requested_by} />
                              </>
                            )}
                          </p>
                        )}
                        {reviewer.decision &&
                          reviewer.review?.number !==
                            reviewer.decision.number && (
                            <p className="m-0 text-muted-foreground">
                              Commented after this decision.
                            </p>
                          )}
                        {!candidateId && (
                          <p className="m-0 text-muted-foreground">
                            Unavailable for new review requests.
                          </p>
                        )}
                      </div>
                      {canManage &&
                        (requested ? (
                          <Button
                            size="icon-xs"
                            variant="ghost"
                            aria-label={`Cancel review request for ${name}`}
                            disabled={disabled}
                            onClick={() =>
                              save(page.version, {
                                kind: "cancel",
                                id: request.id,
                              })
                            }
                          >
                            <XIcon />
                          </Button>
                        ) : (
                          candidateId && (
                            <Button
                              size="icon-xs"
                              variant="ghost"
                              aria-label={`Re-request review from ${name}`}
                              disabled={disabled}
                              onClick={() =>
                                save(page.version, {
                                  kind: "request",
                                  actor_id: candidateId,
                                })
                              }
                            >
                              <RotateCwIcon />
                            </Button>
                          )
                        ))}
                    </li>
                  );
                })}
              </ul>
            ) : (
              <p className="text-muted-foreground">No reviews yet.</p>
            )}
            {(after || page.next !== null) && (
              <div className="discussion-actions">
                {after && (
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={() => setAfter(undefined)}
                  >
                    First reviewer page
                  </Button>
                )}
                {page.next !== null && (
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={() => setAfter(page.next ?? undefined)}
                  >
                    More reviewers
                  </Button>
                )}
              </div>
            )}
            {!open && mutation.error && (
              <FieldError>{mutation.error}</FieldError>
            )}
            {!open && mutation.conflict && (
              <Button
                variant="outline"
                size="sm"
                onClick={() => {
                  resource.retry();
                  mutation.reset();
                }}
              >
                Reload review requests
              </Button>
            )}
          </section>
        );
      }}
    </Result>
  );
}
