import { notFound } from "next/navigation"
import { ArrowRight } from "lucide-react"
import { BluePlanet } from "@/app/diagrams/blue-planet"
import { CTASection } from "@/components/marketing/cta-section"
import { GuideChoices } from "@/components/marketing/guide-choices"
import { HeroSection } from "@/components/marketing/hero-section"
import { ProductLab } from "@/components/marketing/product-lab"
import { ProductNav } from "@/components/marketing/product-nav"
import {
  ProductHighlights,
  ProductPage,
  ProductQuestions,
} from "@/components/marketing/product-page"
import { WorkflowExample } from "@/components/marketing/workflow-example"
import { productMetadata, productPages } from "@/lib/product-pages"
import { products, productKeys, type Product } from "@/lib/products"
import { examples } from "./examples"
import { guides } from "./guides"
import { highlights, stories } from "./stories"

type Props = { params: Promise<{ product: Product }> }
export const dynamicParams = false
export function generateStaticParams() {
  return productKeys.map((product) => ({ product }))
}

export async function generateMetadata({ params }: Props) {
  const { product } = await params
  if (!products[product]) notFound()
  return productMetadata(product)
}

const questions = {
  models: [
    [
      "Do I need a Hugging Face endpoint?",
      "Git and Git LFS work over the repository’s HTTPS URL. To use hf, enable the optional Hub listener and use its endpoint. An existing LFS file keeps its format. Native Xet transfers can reuse chunks already present.",
    ],
    [
      "How do I check a sharded checkpoint?",
      "Start in an empty directory. Compare every filename in the index with the downloaded files, then check each shard’s size and digest against the reviewed revision. Load the checkpoint with the configuration from that commit.",
    ],
    [
      "Which revision should a deployment use?",
      "Record the full model commit ID after approval, along with the dataset revision and evaluation settings. A branch can advance between review and deployment. A pinned revision lets the deployment retrieve the reviewed weights.",
    ],
  ],
  datasets: [
    [
      "Can I bring a snapshot from Hugging Face?",
      "Yes. Pin the source revision, download the files you have permission to use and commit them with Git LFS. Keep the upstream dataset ID and revision in the import record. The new Crab commit identifies your copy.",
    ],
    [
      "Does a query read the entire dataset?",
      "Check the engine and scan mode. A workbench opened from a row selection uses those loaded rows. Python runs on a browser sample. For a split-wide result, verify the scan setting before execution and check whether the output was capped.",
    ],
    [
      "When should I use Tables instead?",
      "Use Data Studio for individual Parquet files and named splits. Choose Tables for an Apache Iceberg catalog when you need retained snapshots, schema history or comparisons by field ID.",
    ],
  ],
  tables: [
    [
      "Why do I need two IDs?",
      "The Git commit selects the catalog view. The snapshot ID selects a particular version of the table in that view. Record both, plus the namespace and table name, so another reader can find the same retained state.",
    ],
    [
      "Where does a comparison run?",
      "Browser comparisons download both snapshots to your device. Check their sizes first. A server comparison requires compute access as well as permission to read the data.",
    ],
    [
      "Does LIMIT cap the cost of a query?",
      "LIMIT bounds the rows returned. A worker can still read the entire input. The native SQL worker is a preview for administrators and members with compute access. Inspect the plan and actual scan before scheduling repeated work.",
    ],
  ],
  packages: [
    [
      "What do I need to enable registries?",
      "Configure team sign-in and a canonical HTTPS origin on Crab Server. An organization owner creates each registry for one ecosystem. Package routes are unavailable with managed billing.",
    ],
    [
      "Can a Git deploy token install a private package?",
      "Use an expiring read token from the target registry. A Git deploy token grants repository reads. Give the publisher its own write token and keep both credentials in your CI secret store.",
    ],
    [
      "Can I replace a published file?",
      "Changed bytes need a new version. Keep the original version and digest in your release record so existing consumers can verify their downloads. Use a Git release alongside the package for notes and attachments.",
    ],
  ],
} as const

const nextSteps = {
  models: [
    "Put a checkpoint up for review.",
    "Start with one set of weights and the model card a teammate needs to reproduce your result.",
  ],
  datasets: [
    "Bring your first Parquet file.",
    "Open a split at a commit, run a query and send a teammate the evidence behind the chart.",
  ],
  tables: [
    "Review a change to your catalog.",
    "Start with one table and two retained snapshots. Check the field IDs before comparing records.",
  ],
  packages: [
    "Publish a test version.",
    "Create a private registry, upload a small archive and compare the downloaded bytes with the original.",
  ],
}

export default async function PlatformProductPage({ params }: Props) {
  const { product } = await params
  const item = products[product]
  if (!item) notFound()
  const docs = `/docs/server/${product}`
  const Story = stories[product]
  const { links, Guide } = guides[product]
  const [headline, description] = nextSteps[product]
  return (
    <ProductPage product={product}>
      <HeroSection
        label={`Crab Server · ${item.name} · v2 alpha`}
        headline={productPages[product].headline}
        subheadline={item.description}
        primaryCTA={{ href: docs, label: item.guide, icon: ArrowRight }}
        secondaryCTA={{ href: "#example", label: item.example }}
        diagram={
          product === "datasets" ? (
            <BluePlanet />
          ) : (
            <ProductLab product={product} />
          )
        }
      />
      <ProductNav links={links} />
      <ProductHighlights
        label={`${item.name} workflows`}
        features={highlights[product]}
      />
      <Story />
      <div id="try" className="border-y bg-muted/30">
        <WorkflowExample {...examples[product]} />
      </div>
      <Guide />
      <ProductQuestions
        heading={item.questions}
        questions={questions[product]}
        href={`https://github.com/crabbuild/crab/blob/main/server/docs/${item.reference}`}
        action={item.referenceLabel}
      />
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
      <CTASection
        headline={headline}
        description={description}
        primaryCTA={{ href: docs, label: item.guide }}
        secondaryCTA={{ href: "/server", label: "Explore Crab Server" }}
      />
    </ProductPage>
  )
}
