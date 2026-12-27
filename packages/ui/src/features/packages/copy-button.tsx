import { useEffect, useState } from "react";
import { CheckIcon, CopyIcon, CircleAlertIcon } from "lucide-react";
import { Button } from "@/components/ui/button";

export function CopyButton({
  value,
  label = "Copy",
  variant = "outline",
  size = "sm",
  className,
}: {
  value: string | (() => string);
  label?: string;
  variant?: "outline" | "ghost" | "secondary";
  size?: "xs" | "sm" | "icon-xs" | "icon-sm";
  className?: string;
}) {
  const [feedback, setFeedback] = useState<"Copied" | "Copy failed">();

  useEffect(() => {
    if (!feedback) return;
    const timer = window.setTimeout(() => setFeedback(undefined), 1800);
    return () => window.clearTimeout(timer);
  }, [feedback]);

  async function onCopy() {
    try {
      await navigator.clipboard.writeText(
        typeof value === "function" ? value() : value,
      );
      setFeedback("Copied");
    } catch {
      setFeedback("Copy failed");
    }
  }

  const iconOnly = size === "icon-xs" || size === "icon-sm";
  return (
    <Button
      type="button"
      variant={variant}
      size={size}
      className={className}
      aria-label={feedback ?? label}
      aria-live="polite"
      onClick={onCopy}
    >
      {feedback === "Copy failed" ? (
        <CircleAlertIcon aria-hidden="true" className="text-destructive" />
      ) : feedback === "Copied" ? (
        <CheckIcon aria-hidden="true" />
      ) : (
        <CopyIcon aria-hidden="true" />
      )}
      {!iconOnly && <span>{feedback ?? label}</span>}
    </Button>
  );
}
