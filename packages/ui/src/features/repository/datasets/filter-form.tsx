import { Label } from "@/components/ui/label";
import { useId, useState } from "react";
import { CheckIcon } from "@primer/octicons-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { OPERATORS, type Selection } from "./filters";
import type { FilterSeed } from "./model";
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";

function Comparison({
  op,
  setOp,
  scalar = false,
}: {
  op: string;
  setOp: (op: string) => void;
  scalar?: boolean;
}) {
  const id = useId();
  return (
    <div className="grid min-w-36 flex-1 gap-1.5">
      <Label htmlFor={id} className="text-xs font-medium">
        Comparison
      </Label>
      <Select
        value={op}
        onValueChange={(next) => {
          if (next) setOp(next);
        }}
      >
        <SelectTrigger id={id} className="w-full">
          <SelectValue />
        </SelectTrigger>
        <SelectContent
          position="popper"
          align="start"
          className="border border-border"
        >
          <SelectGroup>
            {OPERATORS.slice(0, scalar ? 2 : undefined).map(
              ([value, label]) => (
                <SelectItem key={value} value={value}>
                  {label}
                </SelectItem>
              ),
            )}
          </SelectGroup>
        </SelectContent>
      </Select>
    </div>
  );
}

export function FilterForm({
  columns,
  onApply,
  seed,
}: {
  columns: string[];
  onApply: (selection: Selection) => void;
  seed?: FilterSeed;
}) {
  const list = useId();
  const filterId = useId();
  const [kind, setKind] = useState<string>(seed?.kind ?? "text");
  const [op, setOp] = useState("eq");
  const [boolValue, setBoolValue] = useState("true");
  const [error, setError] = useState("");
  const scalar = kind === "boolean" || kind === "null";
  return (
    <form
      aria-label="Filter dataset rows"
      className="flex flex-wrap items-end gap-2 border-b bg-muted/30 px-3 py-3"
      onSubmit={(event) => {
        event.preventDefault();
        const values = new FormData(event.currentTarget);
        const column = String(values.get("column") ?? "");
        const input =
          kind === "boolean" ? boolValue : String(values.get("value") ?? "");
        const value =
          kind === "text"
            ? JSON.stringify(input)
            : kind === "null"
              ? "null"
              : input.trim();
        if (
          kind === "number" &&
          !/^-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?$/.test(value)
        ) {
          setError("Enter a number, such as 42 or 0.5.");
          return;
        }
        setError("");
        onApply({ action: "filter", conditions: [{ column, op, value }] });
      }}
    >
      <Label className="grid min-w-28 flex-1 gap-1.5 text-xs font-medium">
        Column
        <Input
          name="column"
          list={list}
          required
          maxLength={256}
          placeholder="Column name"
          defaultValue={seed?.column}
        />
        <datalist id={list}>
          {columns.map((column) => (
            <option key={column} value={column} />
          ))}
        </datalist>
      </Label>
      <div className="grid min-w-28 flex-1 gap-1.5">
        <Label htmlFor={`${filterId}-type`} className="text-xs font-medium">
          Type
        </Label>
        <Select
          value={kind}
          onValueChange={(type) => {
            if (!type) return;
            setKind(type);
            setError("");
            if (
              (type === "boolean" || type === "null") &&
              !["eq", "ne"].includes(op)
            )
              setOp("eq");
          }}
        >
          <SelectTrigger id={`${filterId}-type`} className="w-full">
            <SelectValue />
          </SelectTrigger>
          <SelectContent
            position="popper"
            align="start"
            className="border border-border"
          >
            <SelectGroup>
              <SelectItem value="text">Text</SelectItem>
              <SelectItem value="number">Number</SelectItem>
              <SelectItem value="boolean">Boolean</SelectItem>
              <SelectItem value="null">Null</SelectItem>
            </SelectGroup>
          </SelectContent>
        </Select>
      </div>
      <Comparison op={op} setOp={setOp} scalar={scalar} />
      {kind !== "null" &&
        (kind === "boolean" ? (
          <div className="grid min-w-28 flex-1 gap-1.5">
            <Label htmlFor={`${filterId}-bool`} className="text-xs font-medium">
              Value
            </Label>
            <Select
              value={boolValue}
              onValueChange={(next) => {
                if (next) setBoolValue(next);
              }}
            >
              <SelectTrigger id={`${filterId}-bool`} className="w-full">
                <SelectValue />
              </SelectTrigger>
              <SelectContent
                position="popper"
                align="start"
                className="border border-border"
              >
                <SelectGroup>
                  <SelectItem value="true">True</SelectItem>
                  <SelectItem value="false">False</SelectItem>
                </SelectGroup>
              </SelectContent>
            </Select>
          </div>
        ) : (
          <Label className="grid min-w-28 flex-1 gap-1.5 text-xs font-medium">
            Value
            <Input
              key={kind}
              name="value"
              maxLength={4094}
              inputMode={kind === "number" ? "decimal" : undefined}
              required={kind === "number"}
              aria-invalid={!!error}
            />
          </Label>
        ))}
      <Button type="submit" variant="secondary" className="max-sm:w-full">
        <CheckIcon /> Apply filter
      </Button>
      {error && (
        <p role="alert" className="w-full text-sm text-destructive">
          {error}
        </p>
      )}
    </form>
  );
}

export function IntegerFilterForm({
  column,
  onApply,
}: {
  column: string;
  onApply: (selection: Selection) => void;
}) {
  const [error, setError] = useState("");
  const errorId = useId();
  const [op, setOp] = useState("eq");
  return (
    <form
      aria-label="Filter dataset rows"
      className="flex flex-wrap items-end gap-2 border-b bg-muted/30 px-3 py-3"
      onSubmit={(event) => {
        event.preventDefault();
        const value = String(
          new FormData(event.currentTarget).get("value") ?? "",
        ).trim();
        if (
          !/^-?\d{1,19}$/.test(value) ||
          BigInt.asIntN(64, BigInt(value)) !== BigInt(value)
        ) {
          setError("Enter a signed 64-bit integer.");
          return;
        }
        setError("");
        onApply({
          action: "filter",
          conditions: [{ column, op, value: JSON.stringify(value) }],
        });
      }}
    >
      <Comparison op={op} setOp={setOp} />
      <Label className="grid min-w-44 flex-1 gap-1.5 text-xs font-medium wrap-anywhere">
        {column} {OPERATORS.find(([value]) => value === op)?.[1].toLowerCase()}
        <Input
          name="value"
          inputMode="text"
          maxLength={20}
          required
          aria-invalid={!!error}
          aria-describedby={error ? errorId : undefined}
          onChange={() => setError("")}
        />
      </Label>
      <Button type="submit" variant="secondary" className="max-sm:w-full">
        <CheckIcon /> Apply filter
      </Button>
      {error && (
        <p
          id={errorId}
          role="alert"
          className="w-full text-sm text-destructive"
        >
          {error}
        </p>
      )}
    </form>
  );
}
