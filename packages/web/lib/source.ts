import { cliDocs, sdkDocs, serverDocs } from 'collections/server';
import { loader } from 'fumadocs-core/source';
import type * as PageTree from 'fumadocs-core/page-tree';
import { getSidebarIcon } from '@/components/docs/docs-sidebar-icons';
import { createElement } from 'react';

function extractSlugFromUrl(url: string): string {
  const [, , product, ...slugs] = url.split("/");
  return slugs.join("/") || product;
}

function extractSlugFromFolder(item: PageTree.Folder): string {
  if (item.index) {
    return extractSlugFromUrl(item.index.url);
  }
  if (item.$id) {
    const parts = item.$id.split(":");
    const last = parts[parts.length - 1];
    if (last) return last;
  }
  return "";
}

/** Sections to hide from the public sidebar */
const HIDDEN_SECTIONS = new Set(["design"]);

function removeHiddenSections(nodes: PageTree.Node[]): PageTree.Node[] {
  return nodes.filter((node) => {
    if (node.type === 'folder') {
      const slug = extractSlugFromFolder(node);
      if (HIDDEN_SECTIONS.has(slug)) return false;
      node.children = removeHiddenSections(node.children);
    }
    if (node.type === 'page') {
      const slug = extractSlugFromUrl(node.url);
      // Also hide individual pages under hidden sections
      for (const hidden of HIDDEN_SECTIONS) {
        if (slug.startsWith(`${hidden}/`)) return false;
      }
    }
    return true;
  });
}

function attachIcons(nodes: PageTree.Node[]) {
  for (const node of nodes) {
    if (node.type === 'separator') continue;
    const slug = node.type === 'folder'
      ? extractSlugFromFolder(node)
      : extractSlugFromUrl(node.url);
    const Icon = getSidebarIcon(slug);
    if (Icon) node.icon = createElement(Icon, {
      className: "text-fd-muted-foreground size-4 shrink-0",
      "aria-hidden": true,
    });
  }
}

export const serverSource = loader({
  baseUrl: '/docs/server',
  source: serverDocs.toFumadocsSource(),
});
attachIcons(serverSource.pageTree.children);

export const cliSource = loader({
  baseUrl: '/docs/cli',
  source: cliDocs.toFumadocsSource(),
});
cliSource.pageTree.children = removeHiddenSections(cliSource.pageTree.children);
attachIcons(cliSource.pageTree.children);

export const sdkSource = loader({
  baseUrl: '/docs/sdk',
  source: sdkDocs.toFumadocsSource(),
});

export const docPages = [
  ...serverSource.getPages(),
  ...cliSource.getPages(),
  ...sdkSource.getPages(),
];
