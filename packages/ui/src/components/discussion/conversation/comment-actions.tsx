import {
  createContext,
  useContext,
  useState,
  type ReactNode,
  type RefObject,
} from "react";
import {
  CheckIcon,
  CopyIcon,
  EllipsisIcon,
  LinkIcon,
  ListPlusIcon,
  PencilIcon,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";

export const CreateSubIssue = createContext<
  ((body: string, href: string) => void) | undefined
>(undefined);

export function CommentActions({
  href,
  body,
  label,
  triggerRef,
  disabled,
  edit,
  moderation,
}: {
  href: string;
  body?: string;
  label: string;
  triggerRef: RefObject<HTMLButtonElement | null>;
  disabled?: boolean;
  edit?: { label: string; run: () => void };
  moderation: ReactNode;
}) {
  const createSubIssue = useContext(CreateSubIssue);
  const [open, setOpen] = useState(false);
  const [copied, setCopied] = useState("");
  const [error, setError] = useState<string>();
  async function copy(value: string, message: string) {
    try {
      await navigator.clipboard.writeText(value);
      setCopied(message);
      setOpen(false);
    } catch {
      setError("Unable to copy. Allow clipboard access and try again.");
    }
  }
  return (
    <div className="ml-auto shrink-0 self-start">
      <DropdownMenu
        modal={false}
        open={open}
        onOpenChange={(next) => {
          setOpen(next);
          if (next) {
            setCopied("");
            setError(undefined);
          }
        }}
      >
        <DropdownMenuTrigger asChild>
          <Button
            ref={triggerRef}
            variant="ghost"
            size="icon"
            aria-label={label}
            disabled={disabled}
          >
            {copied ? (
              <CheckIcon aria-hidden="true" />
            ) : (
              <EllipsisIcon aria-hidden="true" />
            )}
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent
          align="end"
          className="w-56 max-w-[calc(100vw-2rem)]"
        >
          <DropdownMenuGroup>
            <DropdownMenuItem
              onSelect={(event) => {
                event.preventDefault();
                void copy(
                  new URL(href, window.location.href).href,
                  "Link copied",
                );
              }}
            >
              <LinkIcon aria-hidden="true" /> Copy link
            </DropdownMenuItem>
            {body !== undefined && (
              <DropdownMenuItem
                onSelect={(event) => {
                  event.preventDefault();
                  void copy(body, "Markdown copied");
                }}
              >
                <CopyIcon aria-hidden="true" /> Copy Markdown
              </DropdownMenuItem>
            )}
            {createSubIssue && body && (
              <DropdownMenuItem onSelect={() => createSubIssue(body, href)}>
                <ListPlusIcon aria-hidden="true" /> Create sub-issue
              </DropdownMenuItem>
            )}
          </DropdownMenuGroup>
          {(edit || moderation) && (
            <>
              <DropdownMenuSeparator />
              <DropdownMenuGroup>
                {edit && (
                  <DropdownMenuItem aria-label={edit.label} onSelect={edit.run}>
                    <PencilIcon aria-hidden="true" /> Edit
                  </DropdownMenuItem>
                )}
                {moderation}
              </DropdownMenuGroup>
            </>
          )}
          {error && (
            <p role="alert" className="m-0 px-2 py-2 text-sm text-destructive">
              {error}
            </p>
          )}
        </DropdownMenuContent>
      </DropdownMenu>
      <span role="status" className="sr-only">
        {copied}
      </span>
    </div>
  );
}
