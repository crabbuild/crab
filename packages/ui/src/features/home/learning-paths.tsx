import { useId, useState, type ReactNode } from "react";
import { Award, Check } from "lucide-react";
import { Link } from "@/components/navigation/link";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Tabs, TabsList, TabsTrigger, TabsContent } from "@/components/ui/tabs";
import type { Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import { PlaygroundNext } from "./playground-next";
import {
  readProgress,
  storeProgress,
  qualitySql,
  modelSql,
} from "./playground-progress";

type Challenge = {
  id: string;
  question: string;
  links: [string, string][];
  answer: string;
  hint: string;
  explanation: string;
};

function Question({
  challenge,
  solved,
  onSolve,
  draftKey,
}: {
  challenge: Challenge;
  solved: boolean;
  onSolve: () => void;
  draftKey: string;
}) {
  const id = useId();
  const [retry, setRetry] = useState(false);
  return (
    <li className="space-y-2 py-3">
      <p id={id} className="font-medium">
        {challenge.question}
      </p>
      <div className="flex flex-wrap gap-x-4 gap-y-1">
        {challenge.links.map(([label, href]) => (
          <Link
            key={href}
            href={href}
            className="font-medium underline underline-offset-2"
          >
            {label}
          </Link>
        ))}
      </div>
      {challenge.id === "chart" && (
        <details>
          <summary className="cursor-pointer">Read chart values</summary>
          <p>Full-day sightings · Harbour 20, Reef 18, Lagoon 10.</p>
        </details>
      )}
      {challenge.id === "gain" && (
        <table className="w-full text-left text-sm tabular-nums">
          <caption className="pb-1 text-left text-xs text-muted-foreground">
            Same 1,000 test cases · original sample
          </caption>
          <thead>
            <tr>
              <th>Model</th>
              <th>Correct</th>
              <th>Accuracy</th>
            </tr>
          </thead>
          <tbody>
            <tr>
              <th scope="row">Baseline</th>
              <td>718</td>
              <td>71.8%</td>
            </tr>
            <tr>
              <th scope="row">Revised</th>
              <td>950</td>
              <td>95.0%</td>
            </tr>
          </tbody>
        </table>
      )}
      {solved ? (
        <p role="status">
          <Check
            aria-hidden="true"
            className="mr-1 inline size-4 text-(--success)"
          />
          {challenge.explanation}
        </p>
      ) : (
        <form
          className="space-y-2"
          onSubmit={(event) => {
            event.preventDefault();
            const value = new FormData(event.currentTarget).get("count");
            if (typeof value === "string" && value.trim() === challenge.answer)
              onSolve();
            else setRetry(true);
          }}
        >
          <div className="flex items-center gap-2">
            <Input
              required
              inputMode="numeric"
              name="count"
              placeholder="Your count"
              aria-labelledby={id}
              aria-invalid={retry}
              aria-describedby={retry ? id + "-hint" : undefined}
              defaultValue={readProgress(draftKey) ?? ""}
              onChange={(event) => {
                setRetry(false);
                storeProgress(draftKey, event.target.value);
              }}
              className="max-w-36"
            />
            <Button size="sm" variant="outline" type="submit">
              Check answer
            </Button>
          </div>
          {retry && (
            <p role="alert" id={id + "-hint"}>
              Try again. {challenge.hint}
            </p>
          )}
        </form>
      )}
    </li>
  );
}

export function LearningPaths({
  enabled,
  hello,
  datasets,
  samples,
  complete,
  personal,
  children,
}: {
  enabled?: boolean;
  hello: Repository;
  datasets: Repository;
  samples: Repository[];
  complete: boolean;
  personal: string | null;
  children: ReactNode;
}) {
  const key = "crab.playground.paths." + hello.id;
  const [active, setActive] = useState(() => readProgress(key) ?? "git");
  const [retrying, setRetrying] = useState(false);
  const [answers, setAnswers] = useState(() =>
    (readProgress(key + ".answers") ?? "").split(",").filter(Boolean),
  );
  // Older volumes keep their five-step walkthrough until the next replay.
  if (!enabled) return children;
  function save(next: string[]) {
    setAnswers(next);
    storeProgress(key + ".answers", next.join(","));
  }
  function query(split: string, sql: string) {
    return repoHref(datasets, {
      view: "datasets",
      rev: "main",
      panel: "sql",
      config: "expedition",
      split,
      sql,
    });
  }
  const root = "/" + encodeURIComponent(hello.owner);
  const paths: {
    id: string;
    label: string;
    title: string;
    badge: string;
    needs?: string;
    challenges: Challenge[];
  }[] = [
    {
      id: "git",
      label: "Git · 5 min",
      title: "My first repository",
      badge: "Contributor",
      challenges: [],
    },
    {
      id: "data",
      label: "Data · 10 min",
      title: "From data to discovery",
      badge: "Data detective",
      needs: "gallery",
      challenges: [
        {
          id: "temperature",
          question:
            "Run the quality query. How many training rows lack a temperature?",
          links: [
            ["Open quality query", query("train", qualitySql)],
            ["Read the data card", root + "/datasets/blob/main/DATA_CARD.md"],
          ],
          answer: "80",
          hint: "Read the missing column. Each hundredth visit has a blank reading.",
          explanation:
            "80 of 8,000 readings are missing. A blank is different from zero.",
        },
        {
          id: "chart",
          question:
            "In the full-day chart, how many more sightings did Harbour record than Reef?",
          links: [
            ["Inspect the chart", root + "/gallery/blob/main/sightings.svg"],
            [
              "Review its history",
              root + "/gallery/commits/main/sightings.svg",
            ],
            ["Discuss the result", root + "/gallery/issues/1"],
          ],
          answer: "2",
          hint: "Use the full day on main. Subtract Reef from Harbour.",
          explanation:
            "Harbour leads by 2 sightings, down from 5 in the morning.",
        },
      ],
    },
    {
      id: "model",
      label: "AI · 15 min",
      title: "From dataset to AI model",
      badge: "Model reviewer",
      needs: "models",
      challenges: [
        {
          id: "evaluation",
          question:
            "Run the test query. How many labels match the revised rule?",
          links: [
            ["Open test query", query("test", modelSql)],
            [
              "Open weights and select Preview",
              root + "/models/blob/main/classifier.safetensors",
            ],
          ],
          answer: "950",
          hint: "Use the test split. Enter the correct count, not the accuracy percentage.",
          explanation:
            "950 of 1,000 labels match. Every twentieth label reverses the rule.",
        },
        {
          id: "gain",
          question:
            "How many additional cases did the revised classifier get right?",
          links: [
            ["Inspect raw scores", root + "/models/blob/main/metrics.json"],
            ["Review the model card", root + "/models/blob/main/MODEL_CARD.md"],
            ["Check the proposed note", root + "/models/pull/1"],
          ],
          answer: "232",
          hint: "Subtract the baseline correct count from the revised count.",
          explanation:
            "950 − 718 = 232 extra correct predictions, a gain of 23.2 percentage points.",
        },
      ],
    },
  ];
  const available = paths.filter(
    (p) => !p.needs || samples.some((repo) => repo.name === p.needs),
  );
  const selected = available.find((p) => p.id === active) ?? paths[0];
  const earned = available.filter((p) =>
    p.id === "git"
      ? complete
      : p.challenges.every((c) => answers.includes(c.id)),
  );
  const current = selected.challenges.map(({ id }) => id);
  const solved = current.filter((id) => answers.includes(id)).length;
  const next = available.find((p) => !earned.includes(p));
  function select(id: string) {
    setRetrying(false);
    setActive(id);
    storeProgress(key, id);
  }
  return (
    <Tabs value={selected.id} onValueChange={select} className="min-w-0 gap-3">
      <TabsList
        aria-label="Blue Planet learning paths"
        className="h-auto w-full flex-wrap"
      >
        {available.map((p) => (
          <TabsTrigger key={p.id} value={p.id} className="h-8 text-xs">
            {p.label}
          </TabsTrigger>
        ))}
      </TabsList>
      <TabsContent
        value={selected.id}
        key={selected.id}
        className="min-w-0 space-y-3"
      >
        <h3 className="font-semibold">{selected.title}</h3>
        {selected.id === "git" ? (
          children
        ) : (
          <>
            <p className="text-muted-foreground">
              Explore the original samples, then return here to check your
              counts. Answers stay in this browser.
            </p>
            <p role="status">
              {solved} of {selected.challenges.length} correct
            </p>
            <ol className="divide-y">
              {selected.challenges.map((c) => (
                <Question
                  key={c.id}
                  challenge={c}
                  draftKey={key + "." + c.id}
                  solved={answers.includes(c.id)}
                  onSolve={() => {
                    storeProgress(key + "." + c.id, "");
                    save([...answers, c.id]);
                  }}
                />
              ))}
            </ol>
            {solved > 0 &&
              (retrying ? (
                <div className="flex flex-wrap items-center gap-2">
                  Clear correct answers for this path only?
                  <Button
                    size="sm"
                    variant="outline"
                    onClick={() => setRetrying(false)}
                  >
                    Cancel
                  </Button>
                  <Button
                    size="sm"
                    onClick={() => {
                      save(answers.filter((id) => !current.includes(id)));
                      setRetrying(false);
                    }}
                  >
                    Clear answers
                  </Button>
                </div>
              ) : (
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() => setRetrying(true)}
                >
                  Retry this path
                </Button>
              ))}
          </>
        )}
      </TabsContent>
      <div role="status" className="flex flex-wrap items-center gap-2">
        <span className="text-xs text-muted-foreground">
          {earned.length} of {available.length} badges earned
        </span>
        {earned.map((p) => (
          <Badge key={p.id} variant="success">
            <Award aria-hidden="true" />
            {p.badge}
          </Badge>
        ))}
      </div>
      {earned.includes(selected) && next && (
        <Button className="w-fit" size="sm" onClick={() => select(next.id)}>
          Continue to {next.label}
        </Button>
      )}
      {!next && (
        <p role="status" className="font-medium">
          Blue Planet complete. You contributed a change, checked the data and
          evaluated a model.
        </p>
      )}
      {earned.length > 0 && <PlaygroundNext personal={personal} />}
    </Tabs>
  );
}
