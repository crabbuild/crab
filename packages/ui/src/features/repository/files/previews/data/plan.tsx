import { displayCell, type TableData } from "../model";
import { DataExplorer, type TableRows } from "./explorer";

export function QueryPlan({
  data,
  engine,
  state,
}: {
  data: TableData;
  engine: "DuckDB" | "SQLite";
  state: TableRows;
}) {
  return (
    <section className="data-query-plan" aria-label="Query plan" tabIndex={0}>
      {engine === "SQLite" ? (
        <DataExplorer data={data} name="Query plan steps" state={state} />
      ) : (
        data.rows.map(([name, text], index) => (
          <section key={index}>
            <h3>{displayCell(name).replaceAll("_", " ")}</h3>
            <pre>{displayCell(text)}</pre>
          </section>
        ))
      )}
    </section>
  );
}
