import { expressionInterpreter } from "vega-interpreter";
import { loader, parse, View } from "vega";
import { compile, type TopLevelSpec } from "vega-lite";
import { useEffect, useRef, useState } from "react";

export default function PythonVisualization({
  data,
  lite,
}: {
  data: string;
  lite: boolean;
}) {
  const target = useRef<HTMLDivElement>(null);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    const node = target.current;
    if (!node) return;
    let view: View | undefined;
    let disposed = false;
    const deny = async () => {
      throw new Error("Chart output uses inline data.");
    };
    setFailed(false);
    try {
      const spec: unknown = JSON.parse(data);
      if (!spec || typeof spec !== "object" || Array.isArray(spec))
        throw new Error("The chart must be a JSON object.");
      const compiled = lite
        ? compile(spec as TopLevelSpec).spec
        : (spec as ReturnType<typeof compile>["spec"]);
      view = new View(parse(compiled, undefined, { ast: true }), {
        container: node,
        expr: expressionInterpreter,
        loader: { ...loader(), load: deny, sanitize: deny },
        renderer: "canvas",
      });
      void view.runAsync().catch(() => {
        if (!disposed) setFailed(true);
      });
    } catch {
      setFailed(true);
    }
    return () => {
      disposed = true;
      view?.finalize();
      node.replaceChildren();
    };
  }, [data, lite]);

  return failed ? (
    <p role="alert" className="text-sm text-destructive">
      This chart could not render. Check its specification and use inline data.
    </p>
  ) : (
    <div aria-label="Python chart" role="img" className="overflow-auto">
      <div ref={target} aria-hidden="true" />
    </div>
  );
}
