import { Button } from "@/components/ui/button";
import type { LayerRow } from "./inspect/composite";

export function LayerControls({
  rows,
  onChange,
  onReset,
}: {
  rows: LayerRow[];
  onChange: (index: number, visible: boolean) => void;
  onReset: () => void;
}) {
  return (
    <section aria-label="Layers" className="asset-layers">
      <div className="flex items-center justify-between gap-2 border-b px-3 py-2">
        <strong>Layers · {rows.length}</strong>
        <Button variant="ghost" size="xs" onClick={onReset}>
          Reset visibility
        </Button>
      </div>
      <div className="max-h-80 overflow-auto">
        {rows.map(({ name, visible, depth, detail }, i) => (
          <label
            key={i}
            className="flex cursor-pointer items-center gap-2 px-3 py-2 hover:bg-muted"
            style={{ paddingLeft: 12 + Math.min(depth, 8) * 12 }}
          >
            <input
              type="checkbox"
              aria-label={name}
              checked={visible}
              onChange={(e) => onChange(i, e.currentTarget.checked)}
            />
            <span className="min-w-0">
              <span className="block truncate" title={name}>
                {name}
              </span>
              {detail && (
                <span className="block text-muted-foreground">{detail}</span>
              )}
            </span>
          </label>
        ))}
      </div>
    </section>
  );
}
