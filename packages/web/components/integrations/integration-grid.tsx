"use client"

import { IntegrationFilter } from "@/components/integrations/integration-filter"
import { IntegrationCard } from "@/components/integrations/integration-card"
import type { Integration } from "@/lib/integrations"

interface IntegrationGridProps {
  integrations: Integration[]
}

export function IntegrationGrid({ integrations }: IntegrationGridProps) {
  return (
    <IntegrationFilter integrations={integrations}>
      {(filtered) => (
        <div className="grid gap-x-10 sm:grid-cols-2 lg:grid-cols-3 lg:gap-x-14">
          {filtered.map((integration) => (
            <IntegrationCard key={integration.id} integration={integration} />
          ))}
        </div>
      )}
    </IntegrationFilter>
  )
}
