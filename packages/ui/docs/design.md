# UI controls and layout

Use GitHub-style repository layouts with Geist typography
and [semantic colors](https://vercel.com/geist/colors). The app applies the
saved light, dark or system preference before paint.

## Choose a control

Start with the [shared Button](../src/components/ui/button.tsx).
Inside a form, only the save action should submit. For example, in a React
component with `onSave` and `onCancel` handlers, use

```tsx
<form onSubmit={onSave}>
  <Button variant="outline" onClick={onCancel}>Cancel</Button>
  <Button type="submit">Save</Button>
</form>
```

```text
globals.css  →  semantic tokens  →  Button  →  feature form
  all views       both themes       variant     action
```

If every outlined button needs a change, edit the shared variant.
If one form submits unexpectedly, check its button types first.

Generate shadcn additions with [components.json](../components.json).
Review the generated source in [components/ui](../src/components/ui/).

| Task | Component |
| --- | --- |
| Action | `Button` defaults to `type="button"`. Set `type="submit"` for submission. Mark icons with `data-icon`. |
| Labeled form controls | `Field` and `FieldGroup` |
| Input with an attached control | `InputGroup` |
| Form or filter choice, including clear | `FieldSelect` |
| Styled options or grouped actions | `Select` or menu groups and items |
| Project, field or milestone date | `DatePicker` combines Calendar, Popover and Select. |

Keep dates as nullable `YYYY-MM-DD` values without UTC conversion.
Constrain start and target against each other. The server validates ranges.

## Type and spacing

Use Geist Sans for UI and Geist Mono for code and identifiers.
The rem scale follows browser preferences. Sizes below assume the default root.

| Use | Token | Size |
| --- | --- | --- |
| Caption | `text-xs` | 12px |
| Secondary label | `--text-caption` | 13px |
| Body | `text-sm` | 14px |
| Label | `text-base` | 16px |
| Subheading | `text-lg` | 18px |
| Section | `text-xl` | 20px |
| Page | `text-2xl` | 24px |
| Large heading | `text-3xl` | 32px |

Use `text-[length:var(--text-caption)]/5` so `cn` keeps the foreground color.
One spacing unit is `0.25rem`. Match CSS `--spacing(n)` with `gap-*`, `p-*`
and `m-*`. Use half steps for compact controls and explicit renderer measurements.

- Align pages with `--page-gutter` and `--page-block`. Gutters shrink below 900px.
- Center issues, pull requests, labels, milestones and the merge queue within 1136px.
- Space metadata groups once. Nested branches and dependencies own their spacing.
- Let source, tables and roadmaps scroll independently.
- Use radius tokens for small (4px), control (6px), panel (8px), raised (12px) and pill (`radius-full`) corners.

## Color and focus

[shadcn variables](https://ui.shadcn.com/docs/theming) define both themes.
Use white surfaces in light mode and raised cards and popovers in dark mode.
Keep native controls and scrollbars in sync with `color-scheme`.

| Role | Token |
| --- | --- |
| Content, separation, selection, overlay | `background`, `muted`, `secondary`, `popover` |
| Surface boundary | `border` |
| Control edge | `input` (at least 3:1 contrast), `input-hover` |
| Keyboard focus | `ring` (neutral, 2px at 25% opacity) and a solid edge |
| Destructive action | `destructive` and `destructive-foreground` |
| Warnings, errors and badges | `destructive-muted`, `destructive-muted-foreground`, `destructive-border` |

Primitives own focus styling. Give plain links a visible outline. Reserve blue
for information and links. The file workspace follows its [Primer palette](browsing.md#file-workspace).

[Back to the UI README](../README.md)
