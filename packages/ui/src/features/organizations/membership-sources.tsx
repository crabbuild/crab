import { useState, type RefObject } from "react";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { useRequest } from "@/lib/api";
import type { OrganizationMemberSources } from "@/lib/contracts";
import { teamHref } from "./teams/model";

export function MembershipSources({
  organization,
  member,
  name,
  open,
  onOpenChange,
  returnFocus,
  onRetain,
}: {
  organization: string;
  member: string;
  name: string;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  returnFocus: RefObject<HTMLButtonElement | null>;
  onRetain?: () => void;
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        className="max-h-[85dvh] grid-rows-[auto_minmax(0,1fr)]"
        onCloseAutoFocus={(event) => {
          if (returnFocus.current) {
            event.preventDefault();
            returnFocus.current.focus();
          }
        }}
      >
        <DialogHeader>
          <DialogTitle>Membership sources</DialogTitle>
          <DialogDescription className="wrap-anywhere">
            {name}
          </DialogDescription>
        </DialogHeader>
        {open && (
          <SourceList
            organization={organization}
            member={member}
            onRetain={onRetain}
          />
        )}
      </DialogContent>
    </Dialog>
  );
}

function SourceList({
  organization,
  member,
  onRetain,
}: {
  organization: string;
  member: string;
  onRetain?: () => void;
}) {
  const [after, setAfter] = useState<string>();
  const query = new URLSearchParams(after ? { after } : {});
  const state = useRequest<OrganizationMemberSources>(
    `/api/organizations/${organization}/members/${member}/sources?${query}`,
  );
  return (
    <div className="min-w-0 space-y-3 overflow-y-auto">
      <div className="flex flex-wrap gap-2">
        <Button variant="outline" onClick={state.retry}>
          Refresh sources
        </Button>
        {after && (
          <Button variant="outline" onClick={() => setAfter(undefined)}>
            First page
          </Button>
        )}
      </div>
      <Result state={state} timingLabel="Membership sources">
        {({ manual, removed_version, sources, next }) => (
          <>
            <p>
              {manual
                ? "Manual membership retains this member independently of provider groups."
                : "This member has no manual membership grant."}
            </p>
            {removed_version !== null && (
              <p className="text-sm text-muted-foreground">
                An explicit removal prevents automatic re-enrollment. An owner
                must explicitly reinstate this member.
              </p>
            )}
            {sources.length ? (
              <ul className="divide-y rounded-md border">
                {sources.map((source) => (
                  <li
                    className="space-y-1 px-3 py-2 text-sm"
                    key={`${source.team}:${source.generation}`}
                  >
                    <p>
                      {source.enrollment === "enroll_members"
                        ? "Managed enrollment"
                        : "Existing-member team sync"}{" "}
                      ·{" "}
                      {source.effective
                        ? "Effective source"
                        : "Inactive source"}
                    </p>
                    <p className="break-all text-muted-foreground">
                      Provider group: {source.group}
                    </p>
                    <Link
                      className="font-medium"
                      href={teamHref(organization, source.team)}
                    >
                      View team
                    </Link>
                  </li>
                ))}
              </ul>
            ) : (
              <p className="text-sm text-muted-foreground">
                No provider membership sources on this page.
              </p>
            )}
            {!manual && onRetain && (
              <Button onClick={onRetain}>Keep membership manually</Button>
            )}
            {next && (
              <Button variant="outline" onClick={() => setAfter(next)}>
                Next sources
              </Button>
            )}
          </>
        )}
      </Result>
    </div>
  );
}
