import { repoHref } from "@/lib/repository-route";

import { endpoint, type Repository } from "@/lib/api";
import { Link } from "@/components/navigation/link";
import type { CodeThemes } from "@/lib/code-theme";
import { MarkdownRenderer } from "@/components/discussion/markdown-renderer";

function encodePathComponent(value: string) {
  return Array.from(new TextEncoder().encode(value), (byte) =>
    byte.toString(16).padStart(2, "0"),
  ).join("");
}

function inlineRaster(value?: string) {
  return /\.(?:png|jpe?g|gif|webp)$/i.test(value?.split(/[?#]/, 1)[0] ?? "");
}

function repositoryTarget(directory: string, value?: string) {
  if (
    !value ||
    value.startsWith("#") ||
    value.startsWith("/") ||
    /^[a-z][a-z\d+.-]*:/i.test(value)
  )
    return null;
  const [pathAndQuery, fragment] = value.split("#", 2);
  const encodedPath = pathAndQuery.split("?", 1)[0];
  let decodedPath: string;
  try {
    decodedPath = decodeURIComponent(encodedPath);
  } catch {
    return null;
  }
  const components = directory ? directory.split("2f") : [];
  for (const component of decodedPath.split("/")) {
    if (!component || component === ".") continue;
    if (component === "..") {
      if (!components.length) return null;
      components.pop();
    } else {
      components.push(encodePathComponent(component));
    }
  }
  if (!components.length) return null;
  return {
    path: components.join("2f"),
    kind: decodedPath.endsWith("/") ? "Tree" : "Blob",
    fragment: fragment ? `#${fragment}` : "",
  };
}

export function RepositoryMarkdown({
  repo,
  rev,
  revision,
  directory,
  children,
  className,
  theme,
  codeThemes,
}: {
  repo: Pick<Repository, "owner" | "name">;
  rev: string;
  revision: string;
  directory: string;
  children: string;
  className?: string;
  theme: "light" | "dark";
  codeThemes: CodeThemes;
}) {
  return (
    <MarkdownRenderer
      className={className}
      appearance={{ theme, codeThemes }}
      components={{
        a: ({ node: _node, href, children, ...props }) => {
          const target = repositoryTarget(directory, href);
          return target ? (
            <Link
              {...props}
              href={`${repoHref(repo, {
                rev: revision,
                path: target.path,
                kind: target.kind,
              })}${target.fragment}`}
            >
              {children}
            </Link>
          ) : (
            <a {...props} href={href} rel="noreferrer">
              {children}
            </a>
          );
        },
        img: ({ src, alt }) => {
          const target = repositoryTarget(directory, src);
          if (!target)
            return (
              <a
                className="inline-flex min-h-6 items-center"
                href={typeof src === "string" ? src : undefined}
                rel="noreferrer"
              >
                {alt || "View image"}
              </a>
            );
          const blob = endpoint(repo, "blob", {
            rev,
            path_hex: target.path,
          });
          return inlineRaster(src) ? (
            <img
              src={endpoint(repo, "asset", {
                rev,
                path_hex: target.path,
              })}
              alt={alt ?? ""}
              loading="lazy"
            />
          ) : (
            <a className="inline-flex min-h-6 items-center" href={blob}>
              {alt || "View image"}
            </a>
          );
        },
      }}
    >
      {children}
    </MarkdownRenderer>
  );
}
