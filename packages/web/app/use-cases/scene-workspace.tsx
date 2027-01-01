"use client"

import { useState } from "react"
import { Layers3, Sun, Mountain } from "lucide-react"
import { RidgeShot } from "@/app/diagrams/use-case-visuals"

const layers = [
  { name: "Terrain", file: "terrain.usd", size: 6, icon: Mountain },
  { name: "Textures", file: "textures/**", size: 14, icon: Layers3 },
  { name: "Lighting", file: "light.exr", size: 2, icon: Sun },
]

export function SceneWorkspace() {
  const [visible, setVisible] = useState([true, true, true])
  const local = layers.filter((_, i) => visible[i])
  const size = local.reduce((sum, layer) => sum + layer.size, 0)
  return (
    <div className="night-panel overflow-hidden rounded-2xl border bg-card text-foreground shadow-lg shadow-sky-950/10 lg:grid lg:grid-cols-[1.8fr_1fr]">
      <div className="relative flex items-center bg-[#07192e]">
        <RidgeShot
          terrain={visible[0]}
          textures={visible[1]}
          lighting={visible[2]}
        />
        <span className="absolute bottom-4 left-1/2 -translate-x-1/2 font-mono text-xs tracking-widest uppercase sm:bottom-8">
          Ridge · 024
        </span>
      </div>
      <div className="p-5 sm:p-7">
        <fieldset>
          <legend className="font-semibold">Local asset layers</legend>
          <p className="mt-1 text-sm text-muted-foreground">
            Toggle layers to preview a 260 GiB project.
          </p>
          <div className="mt-4 divide-y border-y">
            {layers.map(({ name, size, icon: Icon }, i) => (
              <label
                key={name}
                className="flex cursor-pointer items-center gap-3 py-3 text-sm hover:text-primary"
              >
                <input
                  className="size-4 cursor-pointer accent-primary"
                  type="checkbox"
                  checked={visible[i]}
                  onChange={() =>
                    setVisible(
                      visible.map((v, index) => (index === i ? !v : v))
                    )
                  }
                />
                <Icon className="text-primary" size={17} />
                {name}
                <span className="ml-auto font-mono text-xs">{size} GiB</span>
              </label>
            ))}
          </div>
        </fieldset>
        <div role="status" className="mt-4">
          <p className="text-sm text-muted-foreground">
            <strong className="text-2xl text-foreground tabular-nums">
              {size} GiB
            </strong>{" "}
            local · {260 - size} GiB skipped
          </p>
          <p className="mt-3 text-xs leading-5 text-primary">
            {!visible[0] && size ? (
              "Select Terrain to see these assets on the mountain."
            ) : size ? (
              <code className="[overflow-wrap:anywhere]">
                crab hydrate{" "}
                {local.map(({ file }) => `'shots/ridge/${file}'`).join(" ")}
              </code>
            ) : (
              "The checkout keeps all large files as pointers."
            )}
          </p>
        </div>
      </div>
    </div>
  )
}
