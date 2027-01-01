import { GuideChoices } from "@/components/marketing/guide-choices"
import { WorkflowExample } from "@/components/marketing/workflow-example"
import { examples } from "./examples"
import { notFound } from "next/navigation"
import { ArrowRight, ArrowUpRight } from "lucide-react"
import { BluePlanet } from "@/app/diagrams/blue-planet"
import { HeroSection } from "@/components/marketing/hero-section"
import { ProductLab } from "@/components/marketing/product-lab"
import { MarketingLayout } from "@/components/marketing-layout"
import { createPageMetadata } from "@/lib/metadata"
import { products, productKeys, type Product } from "@/lib/products"

type Props = { params: Promise<{ product: Product }> }
export const dynamicParams = false
export function generateStaticParams() {
  return productKeys.map((product) => ({ product }))
}

export async function generateMetadata({ params }: Props) {
  const { product } = await params
  const item = products[product]
  if (!item) return {}
  return createPageMetadata({
    title: item.name,
    description: item.description,
    path: `/${product}`,
  })
}

export default async function ProductPage({ params }: Props) {
  const { product } = await params
  const item = products[product]
  if (!item) notFound()
  const data = product === "datasets"
  const docs = `/docs/server/${product}`
  return (
    <MarketingLayout>
      <HeroSection
        label={`Crab Server · ${item.name} · v2 alpha`}
        headline={item.headline}
        subheadline={item.description}
        primaryCTA={{ href: docs, label: item.guide, icon: ArrowRight }}
        secondaryCTA={{
          href: "#example",
          label: data ? "Try a query" : "Explore the workflow",
        }}
        diagram={data ? <BluePlanet /> : <ProductLab product={product} />}
      />
      <section id="example" className="border-y bg-muted/35">
        <div className="site-width grid gap-5 py-12 lg:grid-cols-2 lg:gap-16 lg:py-16">
          {data && <ProductLab product={product} />}
          <div className={data ? "grid content-center gap-5" : "contents"}>
            <h2 className="text-3xl font-bold">
              Working with {item.name.toLowerCase()}
            </h2>
            <div>
              <p className="leading-7">{item.use}</p>
              <p className="mt-4 border-l-2 border-primary pl-4 text-sm leading-6 text-muted-foreground">
                {item.limit}
              </p>
              <a
                className="mt-6 inline-flex items-center gap-2 text-sm font-semibold text-primary hover:underline"
                href={`https://github.com/crabbuild/crab/blob/main/server/docs/${item.reference}`}
              >
                {item.referenceLabel} <ArrowUpRight size={16} />
              </a>
            </div>
          </div>
        </div>
      </section>
      <WorkflowExample {...examples[product]} href={docs} action={item.guide} />
      <GuideChoices
        heading="More on Crab Server"
        choices={productKeys
          .filter((key) => key !== product)
          .map((key) => ({
            title: products[key].name,
            detail: products[key].description,
            href: `/${key}`,
          }))}
      />
    </MarketingLayout>
  )
}
