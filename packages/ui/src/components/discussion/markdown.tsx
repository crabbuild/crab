import type { StreamdownProps } from "streamdown";
import type { Element, Root, RootContent } from "hast";
import { useContext, type ReactNode } from "react";
import { Link } from "@/components/navigation/link";
import { useRequest, type Repository } from "@/lib/api";
import { issueTasks } from "./issue-tasks";
import { MarkdownRenderer } from "./markdown-renderer";
import { DiscussionRepository } from "./repository-context";
import { type ReferenceSearch } from "./editor-suggestions";
import {
  maxReferenceLookups,
  referenceMatcher,
  uniqueReferenceHref,
} from "./discussion-references";

type ReferenceContext = {
  source: string;
  repository: Pick<Repository, "id" | "owner" | "name"> | null;
};

const uuid = "[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}";
const attachmentImage = new RegExp(
  `^/api/discussion-attachments/${uuid}/${uuid}$`,
);

function discussionReferences({ source, repository }: ReferenceContext) {
  return (root: Root) => {
    const requests = new Set<string>();
    const matches = referenceMatcher(source, repository);
    function visit(parent: Root | Element) {
      const nodes: RootContent[] = [];
      for (const node of parent.children) {
        if (
          node.type === "element" &&
          !["a", "code", "pre"].includes(node.tagName)
        ) {
          visit(node);
        }
        if (node.type !== "text") {
          nodes.push(node);
          continue;
        }
        let offset = 0;
        for (const match of matches(node)) {
          if (!requests.has(match.url) && requests.size >= maxReferenceLookups)
            continue;
          requests.add(match.url);
          nodes.push(
            { type: "text", value: node.value.slice(offset, match.start) },
            {
              type: "element",
              tagName: "span",
              children: [{ type: "text", value: match.label }],
              properties: {
                dataCrabReference: match.url,
                dataCrabNumber: match.number,
              },
            },
          );
          offset = match.end;
        }
        nodes.push(
          offset ? { ...node, value: node.value.slice(offset) } : node,
        );
      }
      parent.children = nodes as Element["children"];
    }
    visit(root);
  };
}

function PlainReference({
  url,
  number,
  children,
}: {
  url: string;
  number: number;
  children: ReactNode;
}) {
  const { data } = useRequest<ReferenceSearch>(url);
  const href = uniqueReferenceHref(data, number);
  return href ? <a href={href}>{children}</a> : <>{children}</>;
}

export function DiscussionMarkdown({
  children,
  tasks,
}: {
  children: string;
  tasks?: { save?: (body: string) => void; pending: boolean };
}) {
  const repository = useContext(DiscussionRepository);
  const rehypePlugins: NonNullable<StreamdownProps["rehypePlugins"]> = [
    [discussionReferences, { source: children, repository }],
  ];
  if (tasks) rehypePlugins.push([issueTasks, children]);
  const checklist: Pick<
    NonNullable<StreamdownProps["components"]>,
    "input"
  > = tasks
    ? {
        input: ({ node }) => {
          const offset = node?.properties.dataTaskOffset;
          const checked = Boolean(node?.properties.checked);
          return (
            <input
              type="checkbox"
              aria-label={String(node?.properties.ariaLabel ?? "Task")}
              checked={checked}
              disabled={!tasks.save || typeof offset !== "number"}
              aria-disabled={tasks.pending}
              onChange={() => {
                if (tasks.pending || typeof offset !== "number") return;
                tasks.save?.(
                  children.slice(0, offset) +
                    (checked ? " " : "x") +
                    children.slice(offset + 1),
                );
              }}
            />
          );
        },
      }
    : {};
  return (
    <MarkdownRenderer
      rehypePlugins={rehypePlugins}
      components={{
        ...checklist,
        img: ({ src, alt }) =>
          typeof src === "string" && attachmentImage.test(src) ? (
            <img
              className="discussion-attachment-image"
              src={src}
              alt={alt || "View attachment"}
              loading="lazy"
            />
          ) : (
            <a
              className="inline-flex min-h-6 items-center"
              href={typeof src === "string" ? src : undefined}
              rel="noreferrer"
            >
              {alt || "View image"}
            </a>
          ),
        span: ({ node, children, ...props }) => {
          const url = node?.properties.dataCrabReference;
          const number = node?.properties.dataCrabNumber;
          return typeof url === "string" && typeof number === "number" ? (
            <PlainReference url={url} number={number}>
              {children}
            </PlainReference>
          ) : (
            <span {...props}>{children}</span>
          );
        },
        a: ({ node: _node, href, children, ...props }) =>
          href &&
          !href.includes("\\") &&
          /^\/(?:-\/users\/[\da-f-]+|[^/]+\/[^/]+\/(?:issues|pull)\/\d+)$/i.test(
            href,
          ) ? (
            <Link {...props} href={href}>
              {children}
            </Link>
          ) : (
            <a {...props} href={href} rel="noreferrer">
              {children}
            </a>
          ),
      }}
    >
      {children || "_No description provided._"}
    </MarkdownRenderer>
  );
}
