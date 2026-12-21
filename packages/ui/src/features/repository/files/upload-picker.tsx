import { useRef } from "react";
import { Button } from "@/components/ui/button";
import { FileAddedIcon, FileDirectoryIcon } from "@primer/octicons-react";
import { selectedFiles, type SelectedFile } from "./upload";

export function UploadPicker({
  disabled,
  recovery = false,
  select,
}: {
  disabled: boolean;
  recovery?: boolean;
  select: (files: SelectedFile[]) => void;
}) {
  const files = useRef<HTMLInputElement>(null);
  const folder = useRef<HTMLInputElement>(null);
  function choose(input: HTMLInputElement) {
    if (input.files?.length) select(selectedFiles(input.files));
    input.value = "";
  }
  return (
    <div className="flex flex-wrap justify-center gap-2">
      <Button
        variant="outline"
        disabled={disabled}
        onClick={() => files.current?.click()}
      >
        <FileAddedIcon />
        Choose files
      </Button>
      <input
        ref={files}
        type="file"
        hidden
        multiple
        disabled={disabled}
        aria-label={
          recovery ? "Reselect original upload files" : "Choose files to upload"
        }
        onChange={(event) => choose(event.currentTarget)}
      />
      <Button
        variant="outline"
        disabled={disabled}
        onClick={() => folder.current?.click()}
      >
        <FileDirectoryIcon />
        Choose folder
      </Button>
      <input
        ref={(element) => {
          folder.current = element;
          if (element) element.webkitdirectory = true;
        }}
        type="file"
        hidden
        disabled={disabled}
        aria-label={
          recovery
            ? "Reselect original upload folder"
            : "Choose folder to upload"
        }
        onChange={(event) => choose(event.currentTarget)}
      />
    </div>
  );
}
