import type { ComponentProps } from "react";
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";

export function IntegrationSelect({
  id,
  placeholder,
  options,
  ...props
}: ComponentProps<typeof Select> & {
  id: string;
  placeholder?: string;
  options: { value: string; label: string }[];
}) {
  return (
    <Select {...props}>
      <SelectTrigger id={id} className="w-full min-w-0">
        <SelectValue placeholder={placeholder} />
      </SelectTrigger>
      <SelectContent
        position="popper"
        align="start"
        className="w-(--radix-select-trigger-width)"
      >
        <SelectGroup>
          {options.map(({ value, label }) => (
            <SelectItem
              key={value}
              data-value={value}
              value={value}
              className="break-all"
            >
              {label}
            </SelectItem>
          ))}
        </SelectGroup>
      </SelectContent>
    </Select>
  );
}
