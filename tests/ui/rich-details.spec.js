import { test, expect } from "@playwright/test";
import { boot, editor, saved, caretAfter } from "./rich-helpers.js";

// <details> folds: drawn folded (as when read), the summary and the body
// edited in place, the tags written back as they were.

const note =
  "Before.\n\n" +
  '<details>\n<summary>Deduction <span style="color:#b42318">−0.5</span></summary>\n\n' +
  "Inside the fold.\n\n- item one\n\n</details>\n\n" +
  "<details open><summary>Open one</summary>\n\nShown.\n\n</details>\n\n" +
  "After.\n";

test("a fold is drawn folded, opens on its marker, and keeps its tags", async ({
  page,
}) => {
  await boot(page, note);
  const first = editor(page).locator(".rich-details").first();
  await expect(first.locator(".rich-summary")).toHaveText("Deduction −0.5");
  await expect(first.locator(".rich-summary span.rich-html")).toHaveCSS(
    "color",
    "rgb(180, 35, 24)",
  );
  await expect(first.getByText("Inside the fold.")).toBeHidden();
  // Written <details open>: shown open.
  await expect(editor(page).getByText("Shown.")).toBeVisible();
  // The marker opens it; nothing in the note changes.
  const box = await first.locator(".rich-summary").boundingBox();
  await page.mouse.click(box.x - 10, box.y + box.height / 2);
  await expect(first.getByText("Inside the fold.")).toBeVisible();
  expect(await saved(page)).toBe(note);
});

test("typing in a fold's summary and body", async ({ page }) => {
  await boot(page, note);
  await caretAfter(page, "Deduction");
  await page.keyboard.type(" (2.1)");
  // Down from the summary goes into the body, which opens.
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("End");
  await page.keyboard.type(" More.");
  await expect(editor(page).getByText("Inside the fold. More.")).toBeVisible();
  expect(await saved(page)).toBe(
    note
      .replace("Deduction <span", "Deduction (2.1) <span")
      .replace("Inside the fold.", "Inside the fold. More."),
  );
});

test("Ctrl+Shift+D wraps/unwraps with byte-identical round-trip, typed <details> creates fold, and context menu manages open state", async ({
  page,
}) => {
  await boot(page, "First paragraph.\n\nSecond paragraph.\n");
  await caretAfter(page, "First");
  await page.keyboard.press("Control+Shift+D");
  expect(await saved(page)).toBe(
    "<details>\n<summary></summary>\n\nFirst paragraph.\n\n</details>\n\nSecond paragraph.\n",
  );
  // Undo in one step.
  await page.keyboard.press("Control+z");
  expect(await saved(page)).toBe("First paragraph.\n\nSecond paragraph.\n");

  // Wrap via toolbar button and lift back cleanly.
  await page.locator('.editing-tools button[data-edit="details"]').click();
  expect(await saved(page)).toBe(
    "<details>\n<summary></summary>\n\nFirst paragraph.\n\n</details>\n\nSecond paragraph.\n",
  );
  await page.keyboard.press("Control+Shift+D");
  expect(await saved(page)).toBe("First paragraph.\n\nSecond paragraph.\n");

  // Context menu inside details: 默认展开 (check mark toggle) and 取消折叠块.
  await page.keyboard.press("Control+Shift+D");
  await page.keyboard.type("My Summary");
  await editor(page).locator(".rich-summary").click({ button: "right" });
  const menu = page.locator(".rich-menu");
  const defaultOpenItem = menu.getByRole("menuitem", { name: "默认展开" });
  await expect(defaultOpenItem).toHaveAttribute("aria-checked", "false");
  await expect(defaultOpenItem.locator("svg")).toHaveCount(0);
  await defaultOpenItem.click();
  expect(await saved(page)).toBe(
    "<details open>\n<summary>My Summary</summary>\n\nFirst paragraph.\n\n</details>\n\nSecond paragraph.\n",
  );
  await editor(page).locator(".rich-summary").click({ button: "right" });
  await expect(defaultOpenItem).toHaveAttribute("aria-checked", "true");
  await expect(defaultOpenItem.locator("svg")).toHaveCount(1);
  await menu.getByRole("menuitem", { name: "取消折叠块" }).click();
  expect(await saved(page)).toBe(
    "My Summary\n\nFirst paragraph.\n\nSecond paragraph.\n",
  );
});

test("typing <details> + Enter on an empty paragraph creates a fold block", async ({
  page,
}) => {
  await boot(page, "Start.\n");
  await caretAfter(page, "Start.");
  await page.keyboard.press("Enter");
  await page.keyboard.type("<details>");
  await page.keyboard.press("Enter");
  expect(await saved(page)).toBe(
    "Start.\n\n<details>\n<summary></summary>\n\n</details>\n",
  );
});
