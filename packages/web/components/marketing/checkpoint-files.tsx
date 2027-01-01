"use client"

import { useState } from "react"
import {
  Boxes,
  FileCode2,
  FileJson,
  FileText,
  GitCommitHorizontal,
} from "lucide-react"

const files = [
  {
    icon: FileText,
    path: "README.md",
    purpose: "Model card",
    preview: (
      <>
        <h3 className="text-xl font-bold">Reef classifier · v2</h3>
        <p className="mt-2 text-sm leading-6 text-muted-foreground">
          Both runs use the same 1,000 cases from <code>reef-test</code> at{" "}
          <code>7d29c30</code>.
        </p>
        <dl className="mt-5 grid grid-cols-2 gap-4">
          {["Baseline", "Fine-tuned"].map((name, index) => (
            <div key={name} className="border-l-2 border-primary pl-3">
              <dt className="text-sm text-muted-foreground">{name}</dt>
              <dd className="mt-1 text-3xl font-bold">
                {index ? "93.2%" : "90.8%"}
              </dd>
            </div>
          ))}
        </dl>
      </>
    ),
  },
  {
    icon: FileCode2,
    path: "train.py",
    purpose: "Training excerpt",
    preview: (
      <pre className="text-sm leading-7 whitespace-pre-wrap">
        <code>{`config = load_config("config.json")
model = load_model("reef-v1")
model.fit(train, epochs=config["epochs"])
save_weights(model, config["weights"])`}</code>
      </pre>
    ),
  },
  {
    icon: FileJson,
    path: "config.json",
    purpose: "Training settings",
    preview: (
      <pre className="text-sm leading-7 whitespace-pre-wrap">
        <code>
          {JSON.stringify(
            {
              epochs: 8,
              weights: "reef-v2.safetensors",
              evaluation_split: "reef-test",
              dataset_commit: "7d29c30",
            },
            null,
            2
          )}
        </code>
      </pre>
    ),
  },
  {
    icon: Boxes,
    path: "reef-v2.safetensors",
    purpose: "Git LFS object",
    preview: (
      <>
        <p className="flex items-center gap-2 text-lg font-semibold">
          <Boxes className="text-primary" size={21} />
          Checkpoint weights
        </p>
        <p className="mt-3 text-sm leading-6 text-muted-foreground">
          The Git commit tracks a pointer. Git LFS retrieves the corresponding
          file when you check out the model.
        </p>
        <p className="mt-4 text-sm font-medium">
          Verify the file size and digest against the pointer before loading
          these weights.
        </p>
      </>
    ),
  },
]

export function CheckpointFiles() {
  const [index, setIndex] = useState(0)
  const file = files[index]
  return (
    <figure className="overflow-hidden rounded-2xl border bg-card shadow-lg shadow-sky-950/5">
      <figcaption className="flex flex-wrap items-center justify-between gap-2 border-b bg-muted/60 px-5 py-4 text-sm font-semibold sm:px-7">
        reef-classifier
        <span className="flex items-center gap-2 font-mono text-xs text-primary">
          <GitCommitHorizontal size={16} /> a341bc9
        </span>
      </figcaption>
      <div className="grid md:grid-cols-[minmax(16rem,0.8fr)_1.6fr]">
        <div
          role="group"
          aria-label="Files at a341bc9"
          className="space-y-1 border-b p-3 md:border-r md:border-b-0"
        >
          {files.map(({ icon: Icon, path }, i) => (
            <button
              key={path}
              type="button"
              aria-pressed={index === i}
              onClick={() => setIndex(i)}
              className="flex w-full cursor-pointer items-center gap-2 rounded-lg px-3 py-3 text-left font-mono text-xs hover:bg-muted aria-pressed:bg-primary-muted aria-pressed:font-semibold aria-pressed:text-primary sm:text-sm"
            >
              <Icon size={16} className="shrink-0" />
              {path}
            </button>
          ))}
        </div>
        <div
          className="min-h-64 min-w-0 p-5 [overflow-wrap:anywhere] sm:p-7"
          aria-live="polite"
        >
          <p className="section-kicker mb-4">{file.purpose}</p>
          {file.preview}
        </div>
      </div>
    </figure>
  )
}
