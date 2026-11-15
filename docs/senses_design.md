# Senses design: talk, listen, see (design only, no code)

Status: draft for owner approval, 2026-11-13. Base: dev 8589a219. Nothing here is built.

## 1. What this is and is not

The being's mind (rules, memory, learning, decisions) stays ours, with no LLM. Senses only turn input into
data: speech to text, image to labels, text to speech. Each sense output becomes an event in the KORE log,
with its source, time and the sense model's own confidence.

This is not understanding. Hearing or seeing adds new data that the existing rule learner can use. A sense
model trained by someone else will make mistakes; we measure its error rate instead of hiding it.

## 2. Hard rules (apply to every sense)

| # | Rule |
|---|---|
| H1 | Local only. No audio, image or text leaves the laptop. No hosted API. |
| H2 | Off by default. Each sense has its own key in `controller.txt` (default `off`) and its own line in `autonomy_policy.txt` (fail-closed: missing line = refused). |
| H3 | Mic and camera only with consent per session: push-to-talk for the mic; camera only while an on-screen indicator shows and the owner started it. Never always-on, never in the background. |
| H4 | No surveillance: no recording of other people, no face identification, no tracking of anyone. A frame or audio clip that is not from an owner-started session is refused. |
| H5 | Raw audio and video are never stored. Only the derived text or labels are written, as `.kore` events (KORE-only storage). The raw buffer is dropped in memory after processing. |
| H6 | KILL stops every sense immediately, the same KILL file as `dl live`. |
| H7 | Every sense model is a pinned file with a SHA-256 in the doc and checked on load; a mismatch refuses to start. |
| H8 | No new claims: words like "understands", "sees", "alive" stay banned; reports say "speech-to-text produced", "labels produced". |

## 3. Staged order (each stage needs its own owner ok)

| Stage | What | Input | Output event | Tool (offline) | Exit test |
|---|---|---|---|---|---|
| T0 | Talk as text | being's report and questions | (exists) | none | done in Week 1 |
| T1 | Talk by voice | the same text | `said` event (text, time) | Windows built-in speech (SAPI, no install) | speaks the daily questions; KILL stops mid-sentence; no audio file written |
| L1 | Listen, push-to-talk | mic while a key is held | `heard` event (text, model confidence) | whisper.cpp binary + small model, downloaded by the owner by hand | word error rate measured on 50 owner-read sentences; mic closed when key released (tested) |
| L2 | Answer questions by voice | "q1 right", "q2 wrong" spoken | the same `live-feedback` row, with `via=voice` and the heard text | L1 | the owner confirms each heard answer before it is recorded (read-back) |
| V1 | See: images in a folder | images the owner drops into an opt-in folder | `seen` event (labels / OCR text, confidence, file hash) | OCR first (local), small image model later | precision on 100 owner-labelled images; undated or unreadable files reported, not guessed |
| V2 | See: camera, opt-in | frames only during an owner-started session | `seen` event | V1 model | indicator test, session timeout, no frame stored (tested) |

Order: T1, L1, L2, V1, then V2 last. V2 waits until V1 has measured numbers.

### T1 as built (branch senses-t1)

- Command `kore-self <owner> live-say [--dry]`: speaks the live checker's open questions, oldest first, as
  "Question i of n. <text>. Row values: <values>." and prints `i = <question id>` so the owner answers with
  `live-feedback <id> right|wrong`. `--dry` lists them and speaks nothing.
- Gates (fail closed): controller valid with `talk_voice = on`; no KILL; `talk_voice` under [L2] (a new internal
  tool, being actor only). KILL is checked before each question and every 50 ms while speaking; the speech process
  is stopped at once. A question is stopped after 120 s.
- Voice: Windows System.Speech in a child PowerShell; the text goes through an environment variable, never the
  command line; output to the default audio device only, no audio file.
- Deviation from section 3: the `said` record is a row in `<owner>/senses/said.kore` (day, time, number, question
  id, characters, 16-hex text hash, outcome), not an event in the main log, so the live replay is unchanged.
- Not checked: the real voice on this laptop (listing voices was not permitted from the agent shell); the owner runs
  `live-say` the first time.

### T1b (owner, 2026-11-14; branch senses-w2 = T1 on top of live-w2)

- Step 0: the 4 T1 commits were brought onto live-w2 (one conflict in `main.rs`, both modes kept).
- Spoken form: "Question i of n. Flagged row R. Rule 1: <rule in words>. Rule 2: ..." for a flagged row (every rule
  that fired, from the Week 2 per-rule list), "Question i of n. Row R was not flagged. Is it fine?" otherwise.
  Rules in words: `Airport fee at least 0`, `trip distance at most 5000` (symbols and stored-unit notes removed).
  Row values only with `live-say --values` (owner: default = rule names only).
- Pass/fail (written with the plan, before code): P1 dry run on a copy of the day2 home names the rules of every
  open question; P2 KILL stops mid-question; P3 no audio file and no JSON before/after; P4 the owner hears it and
  says it is understandable.
- Results (2026-11-14): P1 **pass** (copy of the day2 home: 5 open questions, each "Flagged row R. Rule 1: Airport
  fee at least 0."; `--values` adds the row values); P2 and P3 **pass** (tests, kept from T1; new test
  `questions_are_spoken_with_rule_names_and_row_values_only_on_request`); P4 **open**: the owner has not heard
  the voice yet.

## 4. How senses feed the mind

- Each `heard` / `seen` event is a normal log row, so the existing rule learner, replay and `live-why` work unchanged.
- Feedback by voice (L2) is still the owner's literal answer: the heard text is read back and confirmed before it
  counts. An unconfirmed heard answer is stored as `heard`, never as feedback.
- The sense model's mistakes are logged as their own error rate (from owner corrections), separate from the rule
  learner's precision.

## 5. Keys (all default off)

`talk_voice`, `listen_ptt`, `listen_model_path`, `listen_model_sha256`, `see_folder`, `see_folder_path`,
`see_camera`, `see_session_max_secs` (default 300). Each needs its `[L2]` line in `autonomy_policy.txt`.

## 6. Open points / limits

1. PyPI is blocked. whisper.cpp and any image model need an offline route the owner approves (a binary and model
   file the owner downloads by hand, hash pinned). Not checked yet.
2. Company laptop policy may block mic or camera access; to be checked by the owner, never worked around.
3. Accuracy on Telugu / Tenglish speech is unknown; L1 measures English and Tenglish sentences separately.
4. Voice adds no reasoning; the value of a sense is measured only by what the rules learn from it.
5. Scheduling: after the 24 h `dl live` run and Week 2 (nightly consolidation), unless the owner says otherwise.

## 7. Owner decisions needed

1. Approve the hard rules H1-H8 as written.
2. Approve the order T1, L1, L2, V1, V2.
3. Which sense model files are acceptable to download, and who downloads them (recommended: the owner, by hand).
