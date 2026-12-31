// Adapted from AI Elements Message (https://elements.ai-sdk.dev/api/registry/message.json).
// Copyright 2023 Vercel, Inc. Licensed under Apache-2.0.
// Crab owns message roles and only server-projected citations may navigate.
import { memo, useContext, type ComponentProps } from "react";
import {
  Streamdown,
  defaultComponents,
  defaultRehypePlugins,
  type Components,
} from "streamdown";
import { code } from "@/components/discussion/code-highlighter";
import {
  keyboardCodeScroll,
  markdownSemantics,
  semanticEmphasis,
} from "@/components/discussion/markdown-renderer";
import { DiscussionCodeTheme } from "@/components/discussion/repository-context";
import { codeThemeChoices } from "@/lib/code-theme";
import { cn } from "@/lib/utils";
import { Diagram } from "./diagram";
import "./message.css";

export function Message({
  from,
  className,
  ...props
}: ComponentProps<"div"> & { from: "user" | "assistant" }) {
  return (
    <div
      className={cn(
        "group flex w-full min-w-0 flex-col gap-2 [overflow-wrap:anywhere]",
        from === "user"
          ? "is-user ml-auto max-w-[90%] justify-end"
          : "is-assistant",
        className,
      )}
      {...props}
    />
  );
}

export function MessageContent({ className, ...props }: ComponentProps<"div">) {
  return (
    <div
      className={cn(
        "flex min-w-0 max-w-full flex-col gap-2 text-sm leading-6",
        "group-[.is-user]:ml-auto group-[.is-user]:rounded-xl group-[.is-user]:bg-muted group-[.is-user]:px-4 group-[.is-user]:py-3 group-[.is-user]:whitespace-pre-wrap",
        className,
      )}
      {...props}
    />
  );
}

// Omit raw HTML. Keep the same inert URL policy even
// when Streamdown repairs an unfinished Markdown link during generation.
const overrides: Components = {
  // Streamdown hides the closing fence's newline visually but copies it.
  // Match visible code so pasting a command doesn't submit it.
  code: ({ children, ...props }) => (
    <defaultComponents.code {...props}>
      {typeof children === "string" ? children.replace(/\n+$/, "") : children}
    </defaultComponents.code>
  ),
  a: ({ children }) => <>{children}</>,
  img: ({ alt }) => <>{alt}</>,
};
const components = { ...semanticEmphasis, ...overrides };
const rehypePlugins = [defaultRehypePlugins.sanitize, markdownSemantics];
const previewPlugins = { code };
const savedPlugins = {
  code,
  renderers: [{ language: "mermaid", component: Diagram }],
};
const controls = {
  code: { copy: true, download: false },
  table: false,
  image: false,
};

export const MessageResponse = memo(function MessageResponse({
  children,
  isAnimating = false,
}: {
  children: string;
  isAnimating?: boolean;
}) {
  const themes =
    useContext(DiscussionCodeTheme)?.codeThemes ??
    codeThemeChoices.github.themes;
  return (
    <div ref={keyboardCodeScroll} className="min-w-0">
      <Streamdown
        className="discussion-markdown agent-markdown"
        mode={isAnimating ? "streaming" : "static"}
        parseIncompleteMarkdown={isAnimating}
        isAnimating={isAnimating}
        caret={isAnimating ? "block" : undefined}
        controls={isAnimating ? false : controls}
        translations={{ copyCode: "Copy code" }}
        plugins={isAnimating ? previewPlugins : savedPlugins}
        shikiTheme={[themes.light, themes.dark]}
        lineNumbers={false}
        codeBlockMaxHeight={420}
        skipHtml
        urlTransform={() => ""}
        components={components}
        rehypePlugins={rehypePlugins}
      >
        {children}
      </Streamdown>
    </div>
  );
});
