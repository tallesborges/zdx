# Job Templates

## Recurring job

```md
---
schedule: "0 8 * * *"
# model: "gemini:gemini-3.8-flash"
# timeout_secs: 900
# max_retries: 1
---

# Goal
<one-sentence goal>

# Inputs
- <source 1>
- <source 2>
- Assumptions: <explicit assumptions>

# Execution Steps
1. <step>
2. <step>

# Output Format
- <required sections / limits>

# Empty State
If <nothing to report condition>: `<short message>.`

# Failure Policy
- If a non-critical source fails, continue with available data and state what failed.
```

## Once job

```md
---
run_at: "2026-10-20T09:00:00-03:00"
# grace_secs: 21600
# model: "gemini:gemini-3.8-flash"
---

# Goal
<one-sentence goal>

# Inputs
- <source>

# Execution Steps
1. <step>

# Output Format
- <required sections / limits>

# Failure Policy
- <error handling rules>
```

## Watch (recurring until end_at)

```md
---
schedule: "*/15 * * * *"
end_at: "2026-10-20T14:00:00-03:00"
---

# Goal
Tell <who> when <condition>, then stop watching.

# Execution Steps
1. If an earlier run already posted the result (see Previous Runs), remove `$ZDX_HOME/jobs/<name>.md` and stop.
2. Check <source> for <condition>.
3. If it does not hold, return `Not yet.` and send nothing.
4. If it holds, send <result> with <delivery skill>, then remove `$ZDX_HOME/jobs/<name>.md`.

# Failure Policy
- If <source> fails, return the error in one line and send nothing; the next check tries again.
```

## Manual-only job

```md
---
# model: "gemini:gemini-3.8-flash"
# timeout_secs: 900
---

# Goal
<one-sentence goal>

# Inputs
- <source>

# Execution Steps
1. <step>

# Output Format
- <required sections / limits>

# Empty State
<what to return when nothing to do>

# Failure Policy
- <error handling rules>
```
