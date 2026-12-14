// Optional backend. With Playwright installed, run
// node --test tests-e2e/browser/recording.test.cjs
const assert = require('node:assert/strict')
const test = require('node:test')
const { chromium } = require('playwright')
const { record } = require('../../src/interpreter/builtins/browser/codegen.cjs')

test('a recorded journey preserves literal text and omits passwords', async () => {
  const browser = await chromium.launch({executablePath: process.env.SOLI_CHROME_PATH})
  try {
    const page = await browser.newPage()
    await page.route('http://127.0.0.1:41233/**', route => route.fulfill({
      contentType: 'text/html',
      body: '<input id="name"><input type=password id="pwd"><button id="submit">OK</button>'
    }))
    const loaded = page.waitForEvent('load')
    const result = record(page, 'http://127.0.0.1:41233/form')
    await loaded
    await page.fill('#name', 'Ada #{2+3}')
    await page.fill('#pwd', 'testpassword')
    await page.click('#submit')
    await page.close()
    const spec = await result
    assert.ok(spec.includes('visit("/form")'))
    assert.ok(spec.includes('fill_in("#name", "Ada \\u0023{2+3}")'))
    assert.ok(spec.includes('fill_in("#pwd", "REPLACE_ME")'))
    assert.ok(!spec.includes('testpassword'))
    assert.ok(spec.includes('click("#submit")'))
    assert.ok(spec.includes('assert_page_path("/form")'))
  } finally {
    await browser.close()
  }
})
