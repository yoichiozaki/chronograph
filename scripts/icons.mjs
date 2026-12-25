// Makes the pictures that show the project's icon where an SVG file does not do, from
// site/assets/icon.svg. By hand, after the icon has changed; needs a Chromium-family browser:
//   node scripts/icons.mjs
//
//   site/assets/icon-48.png    browsers that draw no SVG icons
//   site/assets/icon-180.png   home screens; without the round corners, which those cut themselves
//   site/assets/card.jpg       cards of shared links, 1280 x 640
//
// Each picture names the digest of the icon it was made from; tests/site/test_build_site.py compares.
//
// SPDX-License-Identifier: MIT OR Apache-2.0

import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { crc32 } from "node:zlib";
import { browserChecks } from "../tests/site/browser.mjs";

const ASSETS = "site/assets";
const icon = readFileSync(`${ASSETS}/icon.svg`, "utf8").replaceAll("\r\n", "\n");
const digest = createHash("sha256").update(icon).digest("hex");
const square = icon.replace('rx="15" ', "");
if (square === icon) throw new Error("the icon's badge has no round corners to remove");
const drawing = icon.slice(icon.indexOf("<svg"));

const FONT = 'font-family="Segoe UI, system-ui, -apple-system, Roboto, Helvetica, Arial, sans-serif"';
const card = `<svg xmlns="http://www.w3.org/2000/svg" width="1280" height="640" viewBox="0 0 1280 640">
  <defs>
    <linearGradient id="night" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0" stop-color="#14245a"/>
      <stop offset="1" stop-color="#050a1c"/>
    </linearGradient>
  </defs>
  <rect width="1280" height="640" fill="url(#night)"/>
  <circle cx="1130" cy="742" r="260" fill="none" stroke="#1b2f63" stroke-width="34"/>
  <circle cx="905" cy="612" r="34" fill="#2a4685"/>
  <circle cx="1219" cy="498" r="34" fill="#2a4685"/>
  <svg x="96" y="172" width="296" height="296" viewBox="0 0 64 64">${drawing}</svg>
  <g ${FONT}>
    <text x="448" y="300" fill="#fff" font-size="112" font-weight="700" letter-spacing="-3">Chronograph</text>
    <text x="454" y="372" fill="#c4dcff" font-size="42">Versioned graphs for “what if” questions</text>
    <text x="454" y="436" fill="#ffbe4a" font-size="30" font-weight="600">Rust · Python · WebAssembly</text>
  </g>
</svg>`;

/** The picture with a comment that names the icon it was made from. */
function signed(picture) {
  const source = `icon.svg sha256 ${digest}`;
  const number = (value, bytes) => Buffer.from(value.toString(16).padStart(2 * bytes, "0"), "hex");
  if (picture[0] === 0xff) {
    // JPEG: a comment segment after the first marker.
    const segment = Buffer.concat([Buffer.from([0xff, 0xfe]), number(source.length + 2, 2), Buffer.from(source)]);
    return Buffer.concat([picture.subarray(0, 2), segment, picture.subarray(2)]);
  }
  // PNG: a text chunk after the signature and the header, which take 33 bytes.
  const text = Buffer.from(`tEXtSource\0${source}`, "latin1");
  const chunk = Buffer.concat([number(text.length - 4, 4), text, number(crc32(text), 4)]);
  return Buffer.concat([picture.subarray(0, 33), chunk, picture.subarray(33)]);
}

// Drawn by the processor, whose edges are the same on every machine.
await browserChecks({ name: "icons", site: "site", needs: ["assets/icon.svg"], flags: ["--disable-gpu"] }, async (t) => {
  for (const [name, svg, width, height] of [
    ["icon-48.png", icon, 48, 48],
    ["icon-180.png", square, 180, 180],
    ["card.jpg", card, 1280, 640],
  ]) {
    const data = await t.evaluate(`(async () => {
      const image = new Image();
      image.src = "data:image/svg+xml," + encodeURIComponent(${JSON.stringify(svg)});
      await image.decode();
      const canvas = Object.assign(document.createElement("canvas"), { width: ${width}, height: ${height} });
      canvas.getContext("2d").drawImage(image, 0, 0, ${width}, ${height});
      return canvas.toDataURL("${name.endsWith(".png") ? "image/png" : "image/jpeg"}", 0.92).split(",")[1];
    })()`);
    const picture = signed(Buffer.from(data, "base64"));
    writeFileSync(`${ASSETS}/${name}`, picture);
    t.note(`${name}: ${width} x ${height}, ${(picture.length / 1024).toFixed(1)} KiB`);
  }
});
