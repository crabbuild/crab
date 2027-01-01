import Link from "next/link"
import {
  ArrowRight,
  ArrowUpRight,
  Bot,
  Cloud,
  Code,
  Container,
  Database,
  FlaskConical,
  GitBranch,
  Laptop,
  LineChart,
  type LucideIcon,
} from "lucide-react"
import type { Integration } from "@/lib/integrations"

const icons: Record<Integration["icon"], LucideIcon> = {
  Bot,
  Cloud,
  Code,
  Container,
  Database,
  FlaskConical,
  GitBranch,
  Laptop,
  LineChart,
}

export function IntegrationCard({ integration }: { integration: Integration }) {
  const Icon = icons[integration.icon]
  const external = integration.href.startsWith("https://")
  const Arrow = external ? ArrowUpRight : ArrowRight

  return (
    <Link
      href={integration.href}
      prefetch={false}
      {...(external ? { target: "_blank", rel: "noopener noreferrer" } : {})}
      className="group flex flex-col items-start gap-3 border-t py-6"
    >
      <h3 className="flex items-center gap-3 text-lg font-semibold group-hover:text-primary">
        <Icon size={21} className="shrink-0 text-primary" aria-hidden="true" />
        {integration.name}
      </h3>
      <p className="mb-1 text-sm leading-6 text-muted-foreground">
        {integration.description}
      </p>
      <span className="mt-auto inline-flex items-center gap-2 text-sm font-semibold text-primary group-hover:underline">
        {external ? `${integration.name} docs` : "Get started"}
        <Arrow aria-hidden="true" size={16} />
      </span>
    </Link>
  )
}
