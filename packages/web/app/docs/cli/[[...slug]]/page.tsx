import { CliReferenceExample } from "@/components/docs/cli-reference-example"
import { GuideTools } from "@/components/docs/guide-tools"
import { cliSource } from '@/lib/source';
import { DocsPage, DocsBody } from 'fumadocs-ui/page';
import { getMDXComponents } from '@/mdx-components';
import { notFound, permanentRedirect } from 'next/navigation';
import type { Metadata } from 'next';
import { createPageMetadata } from '@/lib/metadata';
import { StructuredData } from '@/components/structured-data';
import { createBreadcrumbStructuredData } from '@/lib/structured-data';

export default async function CliDocPage({
  params,
}: {
  params: Promise<{ slug?: string[] }>;
}) {
  const { slug } = await params;

  if (!slug || slug.length === 0) {
    permanentRedirect('/docs/cli/getting-started');
  }

  const page = cliSource.getPage(slug);
  if (!page) notFound();

  const MDX = page.data.body;
  const structuredData = createBreadcrumbStructuredData([
    { name: 'Documentation', path: '/docs' },
    { name: page.data.title ?? 'Crab CLI Documentation' },
  ]);

  return (
    <>
      <StructuredData data={structuredData} />
      <DocsPage toc={page.data.toc} id="main-content">
        <GuideTools product="cli" kind={page.data.meta?.contentType} />
        <DocsBody>
          <MDX components={getMDXComponents({})} />
        </DocsBody>
        {page.slugs[0] === "reference" && (
          <CliReferenceExample
            command={page.slugs[1]}
            title={page.data.title}
            description={page.data.description}
          />
        )}
      </DocsPage>
    </>
  );
}

export function generateStaticParams() {
  return cliSource.generateParams();
}

export async function generateMetadata({
  params,
}: {
  params: Promise<{ slug?: string[] }>;
}): Promise<Metadata> {
  const { slug } = await params;
  const page = cliSource.getPage(slug);
  if (!page) return {};

  return createPageMetadata({
    title: page.data.title ?? 'Crab CLI Documentation',
    description: page.data.description ?? 'Crab CLI documentation.',
    path: `/docs/cli/${page.slugs.join('/')}`,
  });
}
