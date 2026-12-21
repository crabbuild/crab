import { useId } from "react";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";

type Declaration = {
  description?: string;
  required?: boolean;
  default?: boolean | string;
} & (
  | { type: "choice"; options: string[] }
  | { type: "number" | "boolean" | "string" }
);

type Declarations = Record<string, Declaration>;
export type DispatchForm = { inputs: Declarations } | { invalid: string };

function needsValue(spec: Declaration) {
  return (
    spec.default === undefined &&
    (spec.required || (spec.type === "choice" && !spec.options.includes("")))
  );
}

// Leave untouched defaults to the pinned workflow. In particular, a large
// numeric default must not round-trip through the browser's Number format.
export function enteredInputs(specs: Declarations, edits: Map<string, string>) {
  const entries: [string, string | number | boolean][] = [];
  for (const [name, spec] of Object.entries(specs)) {
    const value = edits.get(name);
    if (value === undefined || (spec.type === "number" && !value.trim())) {
      if (needsValue(spec)) return { error: `Enter a value for ${name}.` };
      continue;
    }
    if (spec.type === "number") {
      const number = Number(value);
      if (
        !/^[+-]?(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?$/i.test(value.trim()) ||
        !Number.isFinite(number) ||
        (number === 0 && /[1-9]/.test(value.split(/e/i)[0])) ||
        (Number.isInteger(number) && !Number.isSafeInteger(number))
      ) {
        return { error: `Enter a valid number for ${name}.` };
      }
      entries.push([name, number]);
    } else if (spec.type === "boolean") {
      entries.push([name, value === "true"]);
    } else {
      if (spec.type === "string" && !value && needsValue(spec))
        return { error: `Enter a value for ${name}.` };
      entries.push([name, value]);
    }
  }
  return { inputs: Object.fromEntries(entries) };
}

export function InputFields({
  specs,
  edits,
  change,
}: {
  specs: Declarations;
  edits: Map<string, string>;
  change: (next: Map<string, string>) => void;
}) {
  const prefix = useId();
  return Object.entries(specs).map(([name, spec]) => {
    const id = prefix + name;
    const required = needsValue(spec);
    let initial = "";
    if (spec.default !== undefined) initial = String(spec.default);
    else if (!required && spec.type === "boolean") initial = "false";
    else if (!required && spec.type === "number") initial = "0";
    const props = {
      id,
      name,
      value: edits.get(name) ?? initial,
      required,
      "aria-describedby": spec.description ? id + ":help" : undefined,
      onChange: (
        e: React.ChangeEvent<
          HTMLInputElement | HTMLSelectElement | HTMLTextAreaElement
        >,
      ) => change(new Map(edits).set(name, e.target.value)),
    };
    return (
      <div className="grid min-w-0 gap-1" key={name}>
        <label htmlFor={id} className="font-medium">
          {name}
          {required && (
            <span aria-hidden="true" className="text-destructive">
              {" "}
              *
            </span>
          )}
        </label>
        {spec.type === "choice" || spec.type === "boolean" ? (
          <select
            {...props}
            className="h-8 w-full min-w-0 rounded-md border border-input bg-background px-2"
          >
            {required && !edits.has(name) && (
              <option value="" disabled>
                Select a value
              </option>
            )}
            {(spec.type === "choice" ? spec.options : ["true", "false"]).map(
              (option, index) => (
                <option key={index} value={option}>
                  {option || "(empty)"}
                </option>
              ),
            )}
          </select>
        ) : spec.type === "number" ? (
          <Input {...props} inputMode="decimal" spellCheck={false} />
        ) : (
          <Textarea {...props} rows={2} spellCheck={false} />
        )}
        {spec.description && (
          <span id={id + ":help"} className="text-xs text-muted-foreground">
            {spec.description}
          </span>
        )}
      </div>
    );
  });
}
