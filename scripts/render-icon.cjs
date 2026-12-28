// Optional asset build. The ready-to-embed ICO is checked in.
const fs = require("node:fs");
const path = require("node:path");
const { chromium } = require("playwright-core");
const root = path.resolve(__dirname, "..");
async function main() {
  const svg = fs.readFileSync(path.join(root, "resources/app.svg"), "utf8");
  const sizes = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256];
  const header = Buffer.alloc(6 + 16 * sizes.length);
  header.writeUInt16LE(1, 2);
  header.writeUInt16LE(sizes.length, 4);
  const contents = [header];
  let offset = header.length;
  const browser = await chromium.launch({executablePath: process.env.CHROMIUM_EXE});
  try {
    const page = await browser.newPage();
    await page.setContent("<style>body{margin:0}svg{display:block;width:100vw;height:100vh}</style>" + svg);
    for (const [index, n] of sizes.entries()) {
      await page.setViewportSize({width:n, height:n});
      const png = await page.screenshot({omitBackground:true});
      const i = 6 + index * 16;
      header[i] = header[i+1] = n % 256;
      header.writeUInt16LE(1, i+4);
      header.writeUInt16LE(32, i+6);
      header.writeUInt32LE(png.length, i+8);
      header.writeUInt32LE(offset, i+12);
      offset += png.length;
      contents.push(png);
      if (process.env.ICON_PREVIEW) fs.writeFileSync(path.join(process.env.ICON_PREVIEW, "icon-" + n + ".png"), png);
    }
  } finally {
    await browser.close();
  }
  fs.writeFileSync(path.join(root, "resources/app.ico"), Buffer.concat(contents));
}
main().catch(e => {console.error(e); process.exitCode = 1;});
