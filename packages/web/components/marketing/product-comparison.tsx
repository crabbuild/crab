import Link from "next/link"
import { ArrowRight } from "lucide-react"

type Row = [string, string, string]

export function ProductComparison({
  id,
  heading,
  columns,
  rows,
  href,
  action,
}: {
  id: string
  heading: string
  columns: Row
  rows: Row[]
  href: string
  action: string
}) {
  return (
    <section id={id} className="border-y bg-muted/35">
      <div className="site-width py-12 lg:py-16">
        <div className="mb-7 flex flex-wrap items-baseline justify-between gap-4">
          <h2 className="max-w-3xl text-3xl font-bold text-balance sm:text-4xl">
            {heading}
          </h2>
          <Link
            href={href}
            prefetch={false}
            className="inline-flex items-center gap-2 font-semibold text-primary hover:underline"
          >
            {action}
            <ArrowRight size={16} />
          </Link>
        </div>
        <table
          aria-label={heading}
          className="w-full table-fixed text-left text-[.9375rem] leading-6 [overflow-wrap:anywhere]"
        >
          <thead className="max-md:sr-only">
            <tr>
              {columns.map((col) => (
                <th
                  scope="col"
                  key={col}
                  className="pb-3 font-mono text-xs font-medium tracking-wider text-primary uppercase first:w-1/5"
                >
                  {col}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {rows.map(([name, ...fields]) => (
              <tr
                key={name}
                className="border-t align-top max-md:grid max-md:gap-3 max-md:py-5"
              >
                <th
                  scope="row"
                  className="font-semibold max-md:text-base md:py-5 md:pr-6"
                >
                  {name}
                </th>
                {fields.map((field, i) => (
                  <td
                    key={columns[i + 1]}
                    className="text-muted-foreground md:py-5 md:not-last:pr-10"
                  >
                    <span
                      aria-hidden
                      className="mb-1 block font-mono text-xs font-medium tracking-wider text-primary uppercase md:hidden"
                    >
                      {columns[i + 1]}
                    </span>
                    {field}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </section>
  )
}

export function ProductDetails({ items }: { items: [string, string][] }) {
  return (
    <dl className="divide-y border-y">
      {items.map(([term, detail]) => (
        <div
          className="grid gap-1 py-5 sm:grid-cols-[1fr_2fr] sm:gap-6"
          key={term}
        >
          <dt className="font-semibold text-foreground">{term}</dt>
          <dd className="leading-6 text-muted-foreground">{detail}</dd>
        </div>
      ))}
    </dl>
  )
}
