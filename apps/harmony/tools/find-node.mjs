#!/usr/bin/env node
/** 从 uitest dumpLayout 的 JSON 里找出含指定文字的节点及其 bounds（用于自动化点击）。 */
import { readFileSync } from 'node:fs';

const [file, needle] = process.argv.slice(2);
const root = JSON.parse(readFileSync(file, 'utf8'));
const out = [];
function walk(node) {
  if (!node || typeof node !== 'object') return;
  const attrs = node.$attrs || node.attributes || {};
  const text = typeof attrs.text === 'string' ? attrs.text : '';
  if (text.length > 0 && text.includes(needle)) {
    out.push({ text, bounds: attrs.bounds, clickable: attrs.clickable, type: attrs.type });
  }
  for (const key of Object.keys(node)) {
    const value = node[key];
    if (value && typeof value === 'object') walk(value);
  }
}
walk(root);
console.log(JSON.stringify(out, null, 1));
