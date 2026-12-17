import assert from "node:assert/strict";
import { test } from "node:test";
import { focusTiles, hitTest, layoutTiles, placeDisplays } from "../src/lib/screens.ts";

const d = (x: number, y: number, width: number, height: number) => ({ x, y, width, height });

test("显示器按对方桌面上的位置摆，原点挪到左上角；位置对不上（重叠）时排成一排", () => {
  // 副屏在主屏左边、往下错开一点（桌面坐标可以是负的）
  assert.deepEqual(placeDisplays([d(0, 0, 1920, 1080), d(-1280, 200, 1280, 1024)]), [
    { x: 1280, y: 0, w: 1920, h: 1080 },
    { x: 0, y: 200, w: 1280, h: 1024 },
  ]);
  // 上下摆的
  assert.deepEqual(placeDisplays([d(0, 0, 2560, 1440), d(320, -1080, 1920, 1080)]), [
    { x: 0, y: 1080, w: 2560, h: 1440 },
    { x: 320, y: 0, w: 1920, h: 1080 },
  ]);
  // 重叠（例如对方报的坐标和大小不是一种单位）：从左到右一排
  assert.deepEqual(placeDisplays([d(0, 0, 2880, 1800), d(1440, 0, 1920, 1080)]), [
    { x: 0, y: 0, w: 2880, h: 1800 },
    { x: 2880, y: 0, w: 1920, h: 1080 },
  ]);
});

test("摆好的几块整体等比缩放进显示区域，边对齐到整数设备像素、相邻的正好接上", () => {
  const placed = placeDisplays([d(0, 0, 1920, 1080), d(1920, 0, 1920, 1080), d(3840, 0, 1920, 1080)]);
  const { tiles, w, h, scale } = layoutTiles(placed, { w: 2000, h: 1000 });
  assert.equal(scale, 2000 / 5760);
  assert.equal(w, 2000);
  assert.equal(h, Math.round(1080 * scale));
  // 每一块的右边就是下一块的左边：不留缝、不重叠
  assert.equal(tiles[0].x + tiles[0].w, tiles[1].x);
  assert.equal(tiles[1].x + tiles[1].w, tiles[2].x);
  assert.equal(tiles[2].x + tiles[2].w, w);
  for (const t of tiles) assert.ok(Number.isInteger(t.x) && Number.isInteger(t.w));
  // 原始大小：对方的一个像素一个设备像素
  const native = layoutTiles(placed, null);
  assert.deepEqual([native.w, native.h, native.scale], [5760, 1080, 1]);
  assert.deepEqual(native.tiles[1], { x: 1920, y: 0, w: 1920, h: 1080 });
  assert.deepEqual(layoutTiles([], { w: 10, h: 10 }).tiles, []);
});

test("本地放大：整体按倍数放大，每一块的边按放大后的位置取整、相邻的仍然正好接上；有显示区域时不看倍数", () => {
  // 边放大后落在半个像素上（1367 × 2.5 = 3417.5，769 × 2.5 = 1922.5）：左右两块各自取整也不能留缝
  const placed = placeDisplays([d(0, 0, 1367, 769), d(1367, 101, 1921, 1081)]);
  const zoomed = layoutTiles(placed, null, 2.5);
  assert.equal(zoomed.scale, 2.5);
  assert.deepEqual([zoomed.w, zoomed.h], [8220, 2955]);
  assert.deepEqual(zoomed.tiles, [
    { x: 0, y: 0, w: 3418, h: 1923 },
    { x: 3418, y: 253, w: 4802, h: 2702 },
  ]);
  // 1 倍和不给倍数一样
  assert.deepEqual(layoutTiles(placed, null, 1), layoutTiles(placed, null));
  // 有显示区域：按显示区域缩放，不看倍数
  assert.equal(layoutTiles(placed, { w: 1000, h: 1000 }, 3).scale, 1000 / 3288);
});

test("指针落在哪一路画面上：里面就是它，缝里、外面时找最近的一块，坐标夹在 0..1", () => {
  const rects = [
    { left: 0, top: 0, width: 100, height: 100 },
    { left: 100, top: 50, width: 50, height: 50 },
  ];
  assert.deepEqual(hitTest(rects, 50, 50), { index: 0, x: 0.5, y: 0.5 });
  assert.deepEqual(hitTest(rects, 125, 75), { index: 1, x: 0.5, y: 0.5 });
  // 第二块上面的空白：离第二块的上边最近
  assert.deepEqual(hitTest(rects, 145, 10), { index: 1, x: 0.9, y: 0 });
  // 外面：最近的那一块的边上
  assert.deepEqual(hitTest(rects, -20, 120), { index: 0, x: 0, y: 1 });
  assert.equal(hitTest([], 0, 0), null);
});

test("强调一个显示器：它放大，其他的缩略图按在对方桌面上的哪一边放在左边或右边，都在区域里、不重叠", () => {
  // 三块从左到右：强调中间那块，左边一列一块、右边一列一块
  const ds = [d(0, 0, 1920, 1080), d(1920, 0, 2560, 1440), d(4480, 0, 1080, 1920)];
  const area = { w: 2000, h: 1000 };
  const { tiles, w, h } = focusTiles(ds, 1, area, 10);
  assert.ok(w <= area.w && h <= area.h);
  const big = tiles[1];
  assert.ok(Math.abs(big.w / big.h - 2560 / 1440) < 0.01);
  assert.equal(tiles[0].x, 0);
  assert.equal(big.x, tiles[0].w + 10);
  assert.equal(tiles[2].x, big.x + big.w + 10);
  for (const i of [0, 2]) {
    assert.ok(tiles[i].w * tiles[i].h < big.w * big.h / 4);
    assert.ok(tiles[i].y >= 0 && tiles[i].y + tiles[i].h <= h);
  }
  assert.ok(Math.abs(tiles[0].w / tiles[0].h - 1920 / 1080) < 0.02);
});

test("两块时强调右边那块：它在右边放大，左边那块缩小放在左边；强调左边那块时反过来", () => {
  const ds = [d(0, 0, 2560, 1440), d(2560, 180, 1920, 1080)];
  const area = { w: 2000, h: 1000 };
  const right = focusTiles(ds, 1, area, 10).tiles;
  assert.equal(right[0].x, 0);
  assert.equal(right[1].x, right[0].w + 10);
  assert.ok(right[1].w > right[0].w * 3);
  const left = focusTiles(ds, 0, area, 10).tiles;
  assert.equal(left[0].x, 0);
  assert.equal(left[1].x, left[0].w + 10);
  assert.ok(left[0].w > left[1].w * 3);
});
