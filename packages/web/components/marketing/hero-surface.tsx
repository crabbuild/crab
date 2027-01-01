"use client"

import { useRef, type PointerEvent, type ReactNode } from "react"
import { WaveDots } from "@/app/diagrams/data-wave"
import styles from "@/app/diagrams/wave.module.css"
import { cn } from "@/lib/utils"

export function HeroSurface({
  children,
  variant = "page",
}: {
  children: ReactNode
  variant?: "home" | "page" | "split" | "guide"
}) {
  const Root = variant === "home" ? "section" : "div"
  const light = useRef<HTMLDivElement>(null)

  function illuminate(event: PointerEvent<HTMLElement>) {
    const glow = light.current
    if (!glow || !event.isPrimary || !glow.offsetWidth) return

    const bounds = event.currentTarget.getBoundingClientRect()
    glow.style.setProperty("--x", `${event.clientX - bounds.left}px`)
    glow.style.setProperty("--y", `${event.clientY - bounds.top}px`)

    if (event.pointerType !== "touch") {
      glow.style.opacity = "1"
    } else if (event.type === "pointerdown") {
      // A tap can end before the next paint, so give it its own short pulse.
      glow.animate(
        [{ opacity: 0 }, { opacity: 1, offset: 0.2 }, { opacity: 0 }],
        480
      )
    }
  }

  function fade() {
    if (light.current) light.current.style.opacity = "0"
  }

  return (
    <Root
      className={cn(styles.hero, styles[variant])}
      onPointerMove={illuminate}
      onPointerDown={illuminate}
      onPointerLeave={fade}
      onPointerCancel={fade}
    >
      <WaveDots />
      <div ref={light} className={styles.light} aria-hidden="true">
        <div className={styles.highlight}>
          <WaveDots highlight />
        </div>
      </div>
      {children}
    </Root>
  )
}
