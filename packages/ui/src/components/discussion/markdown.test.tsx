import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { DiscussionMarkdown } from "@/components/discussion/markdown";

describe("discussion Markdown", () => {
  it("renders GFM formatting while treating raw HTML and dangerous URLs as untrusted", () => {
    const html = renderToStaticMarkup(
      <DiscussionMarkdown>
        {
          "## Review\n\n- [x] tested\n\n| File | Result |\n| --- | --- |\n| src | passed |\n\n<script>alert(1)</script>\n\n[unsafe](javascript:alert(1))\n\n<img src=x onerror=alert(1)>"
        }
      </DiscussionMarkdown>,
    );
    expect(html).toMatch(/<h2[^>]*>Review<\/h2>/);
    expect(html).toMatch(/<table[\s>]/);
    expect(html).toContain('type="checkbox"');
    expect(html).not.toMatch(/<script|onerror=|javascript:/i);
  });

  it("names task checkboxes from their own Markdown, excluding nested tasks", () => {
    const html = renderToStaticMarkup(
      <DiscussionMarkdown>
        {"- [x] Verify **search**\n  - [ ] Run `tests`"}
      </DiscussionMarkdown>,
    );
    expect(html).toContain('aria-label="Verify search"');
    expect(html).toContain('aria-label="Run tests"');
  });

  it("enables only real tasks in editable descriptions and counts nested and ordered tasks", () => {
    const source =
      "Checklist\n\n- [X] Parent\n  - [ ] Child\n\n1. [ ] Ordered\n\n```\n- [x] Example\n```";
    const html = renderToStaticMarkup(
      <DiscussionMarkdown tasks={{ save: () => {}, pending: false }}>
        {source}
      </DiscussionMarkdown>,
    );
    expect(html).toContain("1 of 3 tasks complete");
    expect(html.match(/<input[^>]+>/g)).toHaveLength(3);
    expect(html).not.toMatch(/<input[^>]* disabled=/);
    const readOnly = renderToStaticMarkup(
      <DiscussionMarkdown tasks={{ pending: false }}>
        {source}
      </DiscussionMarkdown>,
    );
    expect(readOnly.match(/<input[^>]* disabled=/g)).toHaveLength(3);
  });

  it("presents external images as explicit links without loading third-party image requests", () => {
    const html = renderToStaticMarkup(
      <DiscussionMarkdown>
        {"![Design proposal](https://example.com/design.png)"}
      </DiscussionMarkdown>,
    );
    expect(html).toContain('href="https://example.com/design.png"');
    expect(html).toContain("Design proposal");
    expect(html).not.toContain("<img");
  });

  it("renders Markdown alerts and collapsible sections through the safe renderer", () => {
    const html = renderToStaticMarkup(
      <DiscussionMarkdown>
        {
          "<details>\n<summary>Test results</summary>\n\n> [!TIP]\n> **Run** the suite.\n\n<img src=x onerror=alert(1)>\n\n</details>"
        }
      </DiscussionMarkdown>,
    );
    expect(html).toMatch(
      /<details[^>]*><summary[^>]*>Test results<\/summary>[\s\S]*data-kind="tip"[\s\S]*<strong>Run<\/strong>[\s\S]*<\/details>/,
    );
    expect(html).not.toMatch(/<img|onerror=/i);
  });
});

it("keeps stored incomplete syntax literal and footnote targets consistent", () => {
  const html = renderToStaticMarkup(
    <DiscussionMarkdown>
      {"**unfinished\n\nA footnote[^one].\n\n[^one]: Footnote body."}
    </DiscussionMarkdown>,
  );
  expect(html).toContain("**unfinished");
  const target = /href="#([^"]*fn-one)"/.exec(html)?.[1];
  expect(target).toBeTruthy();
  expect(html).toContain(`id="${target}"`);
  const reference = /href="#([^"]*fnref-one)"/.exec(html)?.[1];
  expect(reference).toBeTruthy();
  expect(html).toContain(`id="${reference}"`);
  expect(html).toContain("data-footnote-ref");
});

it("rejects raw reference markers and non-web URL schemes without altering relative paths", () => {
  const html = renderToStaticMarkup(
    <DiscussionMarkdown>
      {
        '<span data-crab-reference="https://tracker.example/lookups" data-crab-number="1">fake</span>\n\n[document](docs/a:b.md)\n\n[unsafe](streamdown:unsafe)\n\n[inline data](data:text/html,bad)'
      }
    </DiscussionMarkdown>,
  );
  expect(html).not.toMatch(
    /tracker\.example|data-crab-reference|streamdown:|data:text/,
  );
  expect(html).toContain('href="docs/a:b.md"');
});
