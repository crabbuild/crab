import { Coastline } from "@/app/diagrams/coastline"

export function CoastalHero({ children }: { children: React.ReactNode }) {
  return (
    <div className="coastal-hero">
      {children}
      <div className="flex justify-end overflow-hidden">
        <Coastline />
      </div>
    </div>
  )
}
