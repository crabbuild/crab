import { DataType } from "apache-arrow/type";
import type { TableData } from "../model";

export type ArrowResult = {
  getChildAt(index: number): {
    get(index: number): unknown;
    type: DataType;
  } | null;
  numRows: number;
  schema: { fields: Array<{ name: string }> };
};

export function batchesToTableData(
  batches: ArrowResult[],
  columns: string[],
  limit: number,
): TableData {
  const totalRows = batches.reduce((total, batch) => total + batch.numRows, 0);
  const rows: unknown[][] = [];
  for (const batch of batches) {
    const vectors = columns.map((_, index) => batch.getChildAt(index));
    for (let row = 0; row < batch.numRows && rows.length < limit; row += 1)
      rows.push(
        vectors.map((vector) => {
          const value = vector?.get(row);
          // React profiles primitive row arrays as JSON. Use the same exact
          // integer strings as the download format, including for 64-bit IDs.
          if (typeof value === "bigint") return value.toString();
          if (value == null || !DataType.isDecimal(vector?.type)) return value;
          // Arrow's decimal values stringify to unscaled integer digits.
          // Keep HUGEINT exact and apply the scale without rounding in JS.
          const scale = vector.type.scale;
          const integer = BigInt(String(value));
          if (scale <= 0) return String(integer * 10n ** BigInt(-scale));
          const negative = integer < 0n;
          const digits = String(negative ? -integer : integer).padStart(
            scale + 1,
            "0",
          );
          return `${negative ? "-" : ""}${digits.slice(0, -scale)}.${digits.slice(-scale)}`;
        }),
      );
  }
  return {
    columns,
    rows,
    totalRows: rows.length,
    note:
      totalRows > limit
        ? `Result capped at ${limit.toLocaleString()} rows. Add filters or aggregation to narrow it.`
        : undefined,
  };
}
