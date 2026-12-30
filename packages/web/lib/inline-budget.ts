// This example covers decoded content. The encoded HTTP body also includes paths and metadata.
export function inlineBudget(kib: number, count: number) {
  const total = kib * count
  const limit = kib > 900 ? 0 : Math.min(1000, Math.floor(4096 / kib))
  const reason =
    limit === 0
      ? "Above the inline file limit"
      : count > limit
        ? "Above the batch limit"
        : "Within the decoded limits"
  return { total, limit, reason }
}
