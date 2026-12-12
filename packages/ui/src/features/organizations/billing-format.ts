const usd = new Intl.NumberFormat("en-US", {
  style: "currency",
  currency: "USD",
});
export const money = (cents: number) => usd.format(cents / 100);
const utcDate = new Intl.DateTimeFormat(undefined, {
  dateStyle: "medium",
  timeZone: "UTC",
});
export const date = (seconds: number) => utcDate.format(seconds * 1000);
