import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"
import { WorkflowExample } from "./workflow-example"

const tasks = [
  {
    label: "Setup",
    heading: "Preview the remote.",
    setup:
      "In an empty directory, replace my-bucket with an existing bucket and my-project with an unused prefix. Configure AWS credentials first.",
    title: "Amazon S3 · dry run",
    code: "crab configure s3://my-bucket/my-project --dry-run",
    check:
      "Review the provider and remote. Follow the setup guide to apply the configuration and run crab doctor.",
    href: "/docs/cli/getting-started/first-repository",
    action: "Create a repository",
  },
  {
    label: "Push",
    heading: "Publish a checkpoint.",
    setup:
      "In a configured test repository with an upstream branch and a tracking rule for the weights, prepare model.safetensors in the root.",
    title: "Stage and inspect",
    code: "crab add model.safetensors\ngit diff --cached --stat",
    check:
      "Review every staged path before committing. Follow the push guide to publish the commit and verify it from another checkout.",
    href: "/docs/cli/daily-workflow/pushing-changes",
    action: "Push the commit",
  },
  {
    label: "Hydrate",
    heading: "Load one file.",
    setup:
      "In a lazy checkout, replace models/v2.bin with a tracked pointer path. Run these commands from the repository root.",
    title: "Selective download",
    code: "crab hydrate models/v2.bin\ncrab storage status",
    check:
      "Open the selected file with your model loader. Other pointers can stay small until you need their data.",
    href: "/docs/cli/daily-workflow/hydrating-files",
    action: "Choose files to hydrate",
  },
  {
    label: "Mount",
    heading: "Browse on demand.",
    setup:
      "For a supported mount setup, replace the repository and empty mount directory with your own paths. Check the backend prerequisites in the guide first.",
    title: "Virtual filesystem",
    code: "crab mount --repo crab://bucket/ml-models --mountpoint /mnt/models",
    check:
      "List the mount from a second terminal and open one file. Reads fetch the content needed for that path.",
    href: "/docs/cli/virtual-filesystem/fuse-mount",
    action: "Check mount requirements",
  },
]
export function InteractiveCliSandbox() {
  return (
    <Tabs defaultValue="Setup" className="gap-0 pt-12">
      <div className="site-width">
        <TabsList
          aria-label="CLI examples"
          className="group-data-horizontal/tabs:h-auto"
        >
          {tasks.map(({ label }) => (
            <TabsTrigger
              value={label}
              key={label}
              className="min-h-9 cursor-pointer sm:px-5 sm:text-sm"
            >
              {label}
            </TabsTrigger>
          ))}
        </TabsList>
      </div>
      {tasks.map(({ label, ...task }) => (
        <TabsContent value={label} key={label} className="text-base">
          <WorkflowExample {...task} />
        </TabsContent>
      ))}
    </Tabs>
  )
}
