export function storedContent(classification: string | undefined) {
  switch (classification) {
    case "LfsPointer":
      return { label: "Git LFS", route: "lfs-content" };
    case "CrabPointer":
      return { label: "Crab", route: "crab-content" };
    default:
      return null;
  }
}
