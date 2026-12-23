// With Playwright Chromium: node tests/fixtures/matrix-compact-activity.cjs
// native_activity_tests locks the Matrix connector's formatted_body to this fixture.
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join, resolve } = require("node:path");
const { pathToFileURL } = require("node:url");

async function main() {
  const modulePath = process.env.SOULSTEADS_PLAYWRIGHT_MODULE;
  const { chromium } = modulePath
    ? await import(pathToFileURL(resolve(modulePath)).href)
    : require("playwright");
  const browser = await chromium.launch({
    executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE || process.env.CHROMIUM_BIN || undefined,
    chromiumSandbox: true,
  });
  try {
    const page = await browser.newPage();
    const html = readFileSync(join(__dirname, "matrix-compact-activity.html"), "utf8");
    await page.setContent('<div id="activity">' + html + '</div>' +
      '<div id="control"><code>printf \'a  b\'</code></div>');
    const blocks = page.locator("#activity > pre");
    assert.equal(await blocks.count(), 2);
    assert.equal(await blocks.nth(0).innerText(),
      "💻 terminal · completed\nprintf 'a  b <a>&'\n💻 terminal · failed\nfalse");
    assert.equal(await blocks.nth(1).innerText(), "💻 terminal · running\npwd");
    assert.equal(await page.locator("#control").innerText(), "printf 'a b'");
    const selected = await blocks.nth(0).locator("code").first().evaluate((element) => {
      const range = document.createRange();
      range.selectNodeContents(element);
      const selection = window.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
      return selection.toString();
    });
    assert.equal(selected, "printf 'a  b <a>&'");
    assert.match(await page.locator("#activity").innerText(), /📖 Reading README\.md/);
    assert.equal(await blocks.locator("strong").count(), 0);
    console.log("Matrix command previews preserve rendered and selected spaces in compact blocks.");
  } finally {
    await browser.close();
  }
}

main().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
