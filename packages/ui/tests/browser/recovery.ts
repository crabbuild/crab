import type { Page } from "@playwright/test";

// Saved work waits behind a header chip named by its panel title, with a
// count for lists of drafts.
export function recoveryChip(page: Page, title: string) {
  return page.getByRole("button", {
    name: new RegExp(`^${title}(?: \\(\\d+\\))?$`),
  });
}

export async function openRecovery(page: Page, title: string) {
  await recoveryChip(page, title).click();
  return page.getByRole("region", { name: title, exact: true });
}
