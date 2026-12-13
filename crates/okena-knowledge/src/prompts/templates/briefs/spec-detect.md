---
name: spec-detect
description: Ask a small model, headless, which spec change, Linear project or ticket an agent session works on
for: spec-detect
model: haiku
---
An agent session named "{session}" has no spec work linked to it. From what it did, decide which OpenSpec change, Linear project or Linear ticket it belongs to. Do not use any tools: everything you may use is below.{brief}

Its branches:
{branches}

Files it changed:
{files}

Its pull requests:
{prs}

The end of its screen:
~~~
{screen}
~~~

Open OpenSpec changes (id: title):
{changes}

My Linear tickets (key: title, project):
{tickets}

Name only a change, ticket or project from the lists above. Answer with one JSON object and nothing after it:
{{"change": "<change id, or null>", "ticket": "<ticket key, or null>", "linear_project": "<project name, or null>", "title": "<a short name for the work>", "confidence": <0 to 1>, "reason": "<one sentence>"}}

A confidence of 0.8 or more means you would bet on it; give 0 when nothing fits.
