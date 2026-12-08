import { expect, test } from "@playwright/test";

test("loads the packaged WASM under /subpath and renders the live AI response", async ({ page }) => {
  const wasm = page.waitForResponse((response) => /\/subpath\/assets\/[^/]+\.wasm$/.test(response.url()));
  await page.goto("./");
  expect((await wasm).ok()).toBe(true);
  await expect(page.locator("#status")).toHaveText("Finished");
  await expect(page.locator("#preview h1 em")).toHaveText("Streaming Markdown");
  await expect(page.locator("#preview")).toContainText("A & B");
  await expect(page.locator("#preview")).not.toContainText("&amp;");
  await expect(page.getByRole("table")).toContainText("Provisional formatting");
  await expect(page.locator("blockquote.alert")).toContainText("Tip");
  await expect(page.locator("#diagram li")).toHaveText(["Chunks", "Parse", "Render"]);
  await expect(page.locator("#pushCalls")).not.toHaveText("0");
});

test("steps through Issue #3 and toggles tail repair while preserving the input position", async ({ page }) => {
  await page.clock.install({ time: 0 });
  await page.clock.pauseAt(1000);
  await page.goto("./");
  const scenario = page.getByLabel("Scenario");
  await scenario.selectOption("2");
  await page.getByRole("button", { name: "Pause" }).click();
  const step = page.getByRole("button", { name: "Step" });
  await step.click();
  await step.click();
  await expect(page.locator(".code-block")).toHaveAttribute("data-closed", "false");
  await step.click();
  await expect(page.locator(".code-block")).toHaveAttribute("data-closed", "true");
  await expect(page.locator(".code-block pre")).toHaveJSProperty("textContent", "x\n");
  await expect(page.locator("#status")).toHaveText("Paused");

  await scenario.selectOption("1");
  await page.getByRole("button", { name: "Pause" }).click();
  for (let index = 0; index < 4; index++) await step.click();
  const pending = page.locator(".pending-link");
  await expect(pending).toHaveText("streaming guide");
  await expect(page.locator("#preview a")).toHaveCount(0);
  const repair = page.getByRole("switch", { name: "Tail repair" });
  await repair.uncheck();
  await expect(pending).toHaveCount(0);
  await expect(page.locator("#preview")).toContainText("[streaming guide](https://");
  await repair.check();
  await expect(pending).toHaveText("streaming guide");
  await step.click();
  await expect(page.getByRole("link", { name: "streaming guide" })).toHaveAttribute("href", "https://commonmark.org/help/");
  await step.click();
  await expect(page.locator("#status")).toHaveText("Finished");
  await expect(pending).toHaveCount(0);
});
