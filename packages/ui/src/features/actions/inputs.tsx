import { Field, FieldLabel, FieldDescription } from "@/components/ui/field";
import {
  Select,
  SelectTrigger,
  SelectValue,
  SelectContent,
  SelectGroup,
  SelectItem,
} from "@/components/ui/select";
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
    const options = spec.type === "choice" ? spec.options : ["true", "false"];
    const current = edits.get(name) ?? initial;
    const props = {
      id,
      name,
      value: current,
      required,
      "aria-describedby": spec.description ? id + ":help" : undefined,
      onChange: (
        e: React.ChangeEvent<HTMLInputElement | HTMLTextAreaElement>,
      ) => change(new Map(edits).set(name, e.target.value)),
    };
    return (
      <Field className="min-w-0 gap-1.5" key={name}>
        <FieldLabel htmlFor={id}>
          {name}
          {required && (
            <span aria-hidden="true" className="text-destructive">
              {" "}
              *
            </span>
          )}
        </FieldLabel>
        {spec.type === "choice" || spec.type === "boolean" ? (
          <Select
            name={name}
            required={required}
            // Radix reserves the empty string for its placeholder. A workflow
            // may legitimately offer an empty choice, so use option positions.
            // A required choice starts unselected even if it offers an empty
            // option. Showing that option would hide that nothing was chosen.
            value={
              options.includes(current) && (!required || edits.has(name))
                ? String(options.indexOf(current))
                : ""
            }
            onValueChange={(value) => {
              if (value)
                change(new Map(edits).set(name, options[Number(value)]));
            }}
          >
            <SelectTrigger
              id={id}
              className="w-full min-w-0"
              aria-describedby={props["aria-describedby"]}
            >
              <SelectValue placeholder="Select a value" />
            </SelectTrigger>
            <SelectContent position="popper" align="start">
              <SelectGroup>
                {options.map((option, i) => (
                  <SelectItem key={i} value={String(i)} data-value={option}>
                    {option || "(empty)"}
                  </SelectItem>
                ))}
              </SelectGroup>
            </SelectContent>
          </Select>
        ) : spec.type === "number" ? (
          <Input {...props} inputMode="decimal" spellCheck={false} />
        ) : (
          <Textarea {...props} rows={2} spellCheck={false} />
        )}
        {spec.description && (
          <FieldDescription id={id + ":help"} className="text-xs">
            {spec.description}
          </FieldDescription>
        )}
      </Field>
    );
  });
}
