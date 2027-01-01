import { GuideExample } from "./guide-example"

export function CliReferenceExample({
  command,
  title,
  description,
}: {
  command?: string
  title?: string
  description?: string
}) {
  const commands =
    command?.startsWith("crab-") && title?.startsWith("crab ")
      ? title.split(" and ")
      : ["crab"]
  return (
    <GuideExample
      title="Check your installed CLI"
      kind="shell"
      examples={[
        ...commands.map((name): [string, string, string] => [
          name + " --help",
          name + " --help",
          description ??
            "Check the supported flags and arguments before running this command.",
        ]),
        [
          "Version",
          "crab version",
          "Compare the version on this computer with the one used by your team or CI runner.",
        ],
      ]}
    />
  )
}
