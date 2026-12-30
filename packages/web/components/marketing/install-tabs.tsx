import { Apple, Monitor, Terminal } from "lucide-react"
import { DocsCodeBlock } from "@/components/docs/docs-code-block"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"

const platforms = [
  {
    name: "macOS",
    icon: Apple,
    shell: "Homebrew",
    command: "brew install crabbuild/tap/crab",
    note: "Homebrew installs Crab and the Git remote helper together.",
  },
  {
    name: "Linux",
    icon: Terminal,
    shell: "Bash",
    command: "curl -fsSL https://docs.crab.build/install.sh | bash",
    note: "For Linux or WSL. Add ~/.crab/bin to your PATH after installation.",
  },
  {
    name: "Windows",
    icon: Monitor,
    shell: "PowerShell",
    command: "irm https://docs.crab.build/install.ps1 | iex",
    note: "Open a new PowerShell window after installation to pick up the updated PATH.",
  },
]

export function InstallTabs() {
  return (
    <section
      id="installation-heading"
      aria-label="Install Crab CLI"
      className="rounded-2xl border bg-muted/60 p-4 sm:p-7"
    >
      <h2 className="mb-5 text-2xl font-semibold">Install Crab CLI</h2>
      <Tabs defaultValue={platforms[0].name} className="gap-0">
        <TabsList
          aria-label="Choose your platform"
          className="h-auto! w-full bg-background p-1"
        >
          {platforms.map(({ name, icon: Icon }) => (
            <TabsTrigger
              key={name}
              value={name}
              className="h-10 sm:text-sm data-active:bg-foreground data-active:text-background dark:data-active:bg-foreground dark:data-active:text-background"
            >
              <Icon className="hidden size-4 sm:block" />
              {name}
            </TabsTrigger>
          ))}
        </TabsList>
        {platforms.map(({ name, command, shell, note }) => (
          <TabsContent key={name} value={name}>
            <DocsCodeBlock
              title={shell}
              icon={<Terminal />}
              className="bg-[#0b223d] text-white [&_button]:text-sky-100 [&_button:hover]:text-white [&>div:first-child]:border-white/15 [&>div:first-child]:text-sky-100"
            >
              <pre className="px-4 py-2 text-sm [overflow-wrap:anywhere] whitespace-pre-wrap">
                <code>{command}</code>
              </pre>
            </DocsCodeBlock>
            <p className="min-h-12 text-sm leading-6 text-muted-foreground">
              {note}
            </p>
          </TabsContent>
        ))}
      </Tabs>
      <p className="mt-3 border-t pt-4 text-sm">
        Check the installed version with{" "}
        <code className="font-semibold">crab version</code>.
      </p>
    </section>
  )
}
