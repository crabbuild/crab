import { memo } from "react";
import type { Diff } from "@agentclientprotocol/sdk";
import { MultiFileDiff } from "@pierre/diffs/react";
import { useEffectiveTheme } from "@/hooks/useEffectiveTheme";
import { diffOptions } from "@/lib/diffTheme";

export default memo(function AgentToolDiff({ path, oldText, newText }: Diff) {
  const theme = useEffectiveTheme();
  return <div className="min-w-0">
    <p className="mb-1 font-mono">{path}</p>
    {oldText === newText ? "No changes" : !newText && oldText == null ? "New empty file" :
      <MultiFileDiff oldFile={{ name: path, contents: oldText ?? "" }} newFile={{ name: path, contents: newText }}
        options={{ ...diffOptions(theme), diffStyle: "unified", disableFileHeader: true, overflow: "wrap" }} />}
  </div>;
});
