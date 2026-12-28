import { useState } from "react";
import { Button } from "@/components/ui/button";
import { Disclosure } from "@/components/ui/collapsible";
import { Result } from "@/components/request/result";
import { useMutation } from "@/components/discussion/mutations";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import type { IcebergCompute, MembershipState } from "@/lib/contracts";

export function ComputeAccess({
  repo,
  csrf,
}: {
  repo: Repository;
  csrf: string;
}) {
  const [open, setOpen] = useState(false);
  const url = endpoint(repo, "tables/compute");
  const access = useRequest<IcebergCompute>(open ? url : null, repo.id);
  const members = useRequest<MembershipState>(
    open ? endpoint(repo, "members") : null,
    repo.id,
  );
  const mutation = useMutation(csrf, repo);
  return (
    <Disclosure
      className="min-w-0 rounded-lg border p-3 text-sm"
      onOpenChange={setOpen}
      summaryClassName="font-medium"
      summary="SQL compute access"
    >
      <p className="my-2 text-muted-foreground">
        Admins can run server SQL. Grant compute to direct members without
        changing their repository role. Grants require current membership and
        resume if the same account rejoins. Higher weights give waiting
        background queries a larger share of available worker time.
      </p>
      {open && (
        <Result state={access}>
          {(policy) => (
            <Result state={members}>
              {({ members }) => {
                const eligible = new Map(members.map((m) => [m.subject, m]));
                const subjects = new Set([
                  ...policy.subjects,
                  ...members
                    .filter((m) => m.access !== "admin")
                    .map((m) => m.subject),
                ]);
                return subjects.size === 0 ? (
                  <p>No additional direct members.</p>
                ) : (
                  <ul className="divide-y">
                    {Array.from(subjects, (subject) => {
                      const allowed = policy.subjects.includes(subject);
                      const member = eligible.get(subject);
                      return (
                        <li
                          key={subject}
                          className="flex flex-wrap items-center justify-between gap-2 py-2"
                        >
                          <span className="min-w-0 break-all">
                            {member?.name ?? "Former member"} ·{" "}
                            <code>{subject}</code>
                            {member?.access === "admin" && " · Admin"}
                          </span>
                          {allowed && member && (
                            <label className="flex items-center gap-2">
                              Weight
                              <select
                                aria-label={`SQL weight for ${subject}`}
                                className="rounded border bg-background px-2 py-1"
                                value={policy.weights?.[subject] ?? 1}
                                disabled={mutation.pending || access.loading}
                                onChange={async (event) => {
                                  const updated =
                                    await mutation.run<IcebergCompute>(
                                      url,
                                      "PUT",
                                      {
                                        revision: policy.revision,
                                        subject,
                                        grant: true,
                                        weight: Number(event.target.value),
                                      },
                                    );
                                  if (updated) access.retry();
                                }}
                              >
                                {[1, 2, 3, 4, 5, 6, 7, 8].map((n) => (
                                  <option key={n} value={n}>
                                    {n}
                                  </option>
                                ))}
                              </select>
                            </label>
                          )}
                          <Button
                            size="sm"
                            variant="outline"
                            disabled={mutation.pending || access.loading}
                            onClick={async () => {
                              const updated =
                                await mutation.run<IcebergCompute>(url, "PUT", {
                                  revision: policy.revision,
                                  subject,
                                  grant: !allowed,
                                });
                              if (updated) access.retry();
                            }}
                          >
                            {allowed ? "Revoke grant" : "Grant compute"}
                          </Button>
                        </li>
                      );
                    })}
                  </ul>
                );
              }}
            </Result>
          )}
        </Result>
      )}
      {mutation.error && (
        <div role="alert">
          {mutation.error}{" "}
          <Button
            variant="link"
            onClick={() => {
              access.retry();
              members.retry();
              mutation.reset();
            }}
          >
            Reload access
          </Button>
        </div>
      )}
    </Disclosure>
  );
}
