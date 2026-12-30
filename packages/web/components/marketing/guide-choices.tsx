import Link from "next/link"
import { ArrowRight } from "lucide-react"

export function GuideChoices({
  heading,
  choices,
}: {
  heading: string
  choices: { title: string; detail: string; href: string }[]
}) {
  return (
    <section className="border-t bg-muted/30">
      <div className="site-width py-12 lg:py-16">
        <h2 className="text-2xl font-bold sm:text-3xl">{heading}</h2>
        <div className="mt-7 grid gap-8 md:grid-cols-3">
          {choices.map(({ title, detail, href }) => (
            <Link
              className="group border-t pt-4"
              href={href}
              prefetch={false}
              key={href}
            >
              <h3 className="flex items-center justify-between gap-2 text-lg font-semibold group-hover:text-primary">
                {title}
                <ArrowRight
                  size={16}
                  className="shrink-0 text-primary motion-safe:transition-transform motion-safe:group-hover:translate-x-1"
                />
              </h3>
              <p className="mt-2 text-sm leading-6 text-muted-foreground">
                {detail}
              </p>
            </Link>
          ))}
        </div>
      </div>
    </section>
  )
}
