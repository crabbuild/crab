// Restore large integer tokens before JS rounding can merge adjacent IDs.
// Decimal and exponent literals keep the server's floating-point semantics.
export function parseExactJson(text: string): unknown {
  return JSON.parse(
    text,
    (_key: string, value: unknown, context?: { source?: string }) => {
      if (
        typeof value !== "number" ||
        !Number.isInteger(value) ||
        Number.isSafeInteger(value)
      )
        return value;
      const token = context?.source;
      if (!token || !("rawJSON" in JSON))
        throw new RangeError(
          "Update your browser to read large integer IDs without rounding.",
        );
      return /^-?\d+$/.test(token) ? BigInt(token) : value;
    },
  );
}

export function exactJson(value: unknown, indent?: number) {
  return JSON.stringify(
    value,
    (_, item: unknown) => {
      if (typeof item !== "bigint") return item;
      if ("rawJSON" in JSON && typeof JSON.rawJSON === "function")
        return JSON.rawJSON(String(item));
      throw new RangeError(
        "Update your browser to write large integer IDs without rounding.",
      );
    },
    indent,
  );
}
