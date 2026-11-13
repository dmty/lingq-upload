import type { Page } from "@playwright/test";
import { expect, seed, test } from "./setup/test";

const PIXEL =
  "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

const footer = (page: Page) => page.getByTestId("sidebar-account");

const cacheSnapshot = (
  page: Page,
  username: string,
  avatarUrl: string | null,
) =>
  page.addInitScript(
    ([u, a]) =>
      localStorage.setItem(
        "cache.languages.v1",
        JSON.stringify({
          username: u,
          avatarUrl: a,
          languages: [],
          fetchedAt: 0,
        }),
      ),
    [username, avatarUrl] as const,
  );

test.describe("sidebar account footer", () => {
  test("hidden without an account", async ({ page }) => {
    await page.goto("/library");
    await page.waitForLoadState("networkidle");
    await expect(footer(page)).toHaveCount(0);
  });

  test("shows name and initial when there is no avatar", async ({ page }) => {
    await seed(page, { __profile__: { username: "dmty", avatar_url: null } });
    await page.goto("/library");
    await expect(footer(page)).toContainText("dmty");
    await expect(page.getByTestId("account-initial")).toHaveText("D");
    await expect(page.getByTestId("account-avatar")).toHaveCount(0);
  });

  test("shows the avatar image", async ({ page }) => {
    await seed(page, { __profile__: { username: "dmty", avatar_url: PIXEL } });
    await page.goto("/library");
    await expect(page.getByTestId("account-avatar")).toBeVisible();
    await expect(page.getByTestId("account-initial")).toHaveCount(0);
  });

  test("unloadable avatar falls back to the initial", async ({ page }) => {
    await seed(page, {
      __profile__: { username: "dmty", avatar_url: "/missing-avatar.png" },
    });
    await page.goto("/library");
    await expect(page.getByTestId("account-initial")).toHaveText("D");
    await expect(page.getByTestId("account-avatar")).toHaveCount(0);
  });

  test("gear opens settings", async ({ page }) => {
    await seed(page, { __profile__: { username: "dmty", avatar_url: null } });
    await page.goto("/library");
    await page.getByRole("button", { name: "Settings", exact: true }).click();
    await expect(page).toHaveURL(/\/settings$/);
  });

  test("offline launch keeps the cached account", async ({ page }) => {
    await cacheSnapshot(page, "dmty", null);
    await seed(page, {
      __profile__: { kind: "Internal", message: "offline" },
    });
    await page.goto("/library");
    await page.waitForLoadState("networkidle");
    await expect(footer(page)).toContainText("dmty");
  });

  test("footer follows a snapshot written by another window", async ({
    page,
  }) => {
    await cacheSnapshot(page, "dmty", null);
    await seed(page, {
      __profile__: { username: "dmty", avatar_url: null },
      __languages__: [{ code: "en", title: "English", known_words: 500 }],
    });
    await page.goto("/library");
    await expect(footer(page)).toContainText("dmty");

    const b = await page.context().newPage();
    await b.goto("/settings");
    await b.waitForLoadState("networkidle");
    await b.evaluate(() =>
      localStorage.setItem(
        "cache.languages.v1",
        JSON.stringify({
          username: "other",
          avatarUrl: null,
          languages: [],
          fetchedAt: 1,
        }),
      ),
    );
    await expect(footer(page)).toContainText("other");

    await b.evaluate(() => localStorage.removeItem("cache.languages.v1"));
    await expect(footer(page)).toHaveCount(0);

    // Page A must be able to fetch again after the other window invalidated.
    await page.getByRole("link", { name: "Add project" }).click();
    await expect(page.getByRole("option", { name: "English" })).toHaveCount(1);
  });
});
