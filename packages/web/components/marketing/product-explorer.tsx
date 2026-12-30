import { ArrowRight, Boxes, Database, Layers, Table2 } from "lucide-react"
import Link from "next/link"

import { productKeys, products } from "@/lib/products"
import { Tabs, TabsList, TabsTrigger, TabsContent } from "@/components/ui/tabs"
import { ProductLab } from "./product-lab"

const useCases = {
  models: { icon: Boxes, task: "Reproduce a training run" },
  datasets: { icon: Database, task: "Query a pinned revision" },
  tables: { icon: Table2, task: "Compare Iceberg snapshots" },
  packages: { icon: Layers, task: "Distribute a build" },
}

export function ProductExplorer() {
  return (
    <section id="platform" className="site-width py-14 lg:py-20">
      <p className="section-kicker">Crab Server</p>
      <h2 className="section-heading">What’s behind a model release?</h2>
      <p className="mt-4 max-w-2xl text-lg leading-7 text-muted-foreground">
        Start with a checkpoint. Trace it back to the tables and datasets that
        shaped it, then publish a library your team can install.
      </p>
      <Tabs defaultValue="models" className="mt-8 gap-0">
        <TabsList
          variant="line"
          aria-label="Explore Crab products"
          className="grid h-auto! w-full grid-cols-2 gap-0 border-y p-0 md:grid-cols-4"
        >
          {productKeys.map((key) => {
            const { icon: Icon, task } = useCases[key]
            return (
              <TabsTrigger
                className="h-full! cursor-pointer justify-start gap-3 rounded-none px-2 py-4 text-left whitespace-normal after:bottom-0! after:bg-primary! hover:bg-primary/5 sm:p-5 data-active:bg-primary/5! data-active:text-primary!"
                value={key}
                key={key}
              >
                <Icon className="size-5 sm:size-6" />
                <span>
                  <span className="block text-base font-semibold lg:text-lg">
                    {products[key].name}
                  </span>
                  <span className="mt-0.5 hidden text-xs leading-5 sm:block lg:text-sm">
                    {task}
                  </span>
                </span>
              </TabsTrigger>
            )
          })}
        </TabsList>
        {productKeys.map((key) => {
          const item = products[key]
          return (
            <TabsContent key={key} value={key}>
              <div className="grid items-center gap-7 pt-10 lg:min-h-[26rem] lg:grid-cols-[.9fr_1.1fr] lg:gap-20">
                <div>
                  <h3 className="text-3xl font-bold text-balance">
                    {item.headline}
                  </h3>
                  <p className="mt-4 text-base leading-7 text-muted-foreground">
                    {item.description}
                  </p>
                  {key === "packages" && (
                    <p className="mt-3 text-sm leading-6 text-muted-foreground">
                      Available with team sign-in and HTTPS. Managed billing
                      currently disables package routes.
                    </p>
                  )}
                  <Link
                    href={`/${key}`}
                    className="mt-6 inline-flex items-center gap-2 text-base font-semibold text-primary hover:underline"
                  >
                    Explore {item.name} <ArrowRight size={17} />
                  </Link>
                </div>
                <ProductLab product={key} />
              </div>
            </TabsContent>
          )
        })}
      </Tabs>
    </section>
  )
}
