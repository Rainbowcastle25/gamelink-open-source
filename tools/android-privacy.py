#!/usr/bin/env python3
"""Render the app's plain headings and paragraphs as a standalone policy page."""
from html import escape
from pathlib import Path

policy = Path(__file__).resolve().parents[1] / "PRIVACY.md"
title, *sections = policy.read_text(encoding="utf-8").strip().split("\n\n")
if not title.startswith("# "):
    raise ValueError("Expected a policy title")
title = escape(title[2:])
print(f"""<!doctype html>
<html lang="en">
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title}</title>
<style>body {{max-width: 42rem; margin: 2rem auto; padding: 0 1rem; font: 1.1rem/1.6 system-ui; overflow-wrap: anywhere}}</style>
<main>
<h1>{title}</h1>""")
for section in sections:
    tag = "h2" if section.startswith("## ") else "p"
    print(f"<{tag}>{escape(section.removeprefix('## '))}</{tag}>")
print("</main></html>")
