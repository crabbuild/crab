import { ArrowRight } from "lucide-react"
import Link from "next/link"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"

export function GuidePicker({
  heading,
  options,
}: {
  heading: string
  options: {
    label: string
    title: string
    detail: string
    action: string
    href: string
  }[]
}) {
  return (
    <Tabs defaultValue={options[0].label} className="min-w-0 gap-5">
      <h2 className="text-2xl font-bold">{heading}</h2>
      <TabsList
        aria-label={heading}
        className="max-w-full group-data-horizontal/tabs:h-auto"
      >
        {options.map(({ label }) => (
          <TabsTrigger
            key={label}
            value={label}
            className="min-h-9 cursor-pointer px-2 sm:px-4 sm:text-sm"
          >
            {label}
          </TabsTrigger>
        ))}
      </TabsList>
      {options.map(({ label, title, detail, action, href }) => (
        <TabsContent key={label} value={label} className="text-base">
          <h3 className="text-lg font-semibold">{title}</h3>
          <p className="mt-2 max-w-xl leading-7 text-muted-foreground">
            {detail}
          </p>
          <Link
            href={href}
            prefetch={false}
            className="mt-4 inline-flex items-center gap-2 font-semibold text-primary hover:underline"
          >
            {action}
            <ArrowRight size={16} />
          </Link>
        </TabsContent>
      ))}
    </Tabs>
  )
}
