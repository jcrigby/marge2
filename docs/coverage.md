# How much of a real setup would run

The scenarios say whether what Marge does is right. This says how much of
what people have it does at all, and so what to build next. Measured with
`tools/corpus` on 25 December 2026.

| Automations from | Load | Of |
|---|---|---|
| Five people's published configurations | 15 | 827 |
| Marge's first demonstration (`jcrigby/marge`) | 0 | 6 |
| Home Assistant's documentation, whole examples | 51 | 1,806 |

Before the older spellings were taken (`automation_spellings`) it was 4 of
the 833 in the first two rows: 691 of them use `trigger:`, `platform:`,
`service:` or one item without a list, which Home Assistant still accepts.
Almost every automation needs more than one thing Marge lacks, so the count
stays low until several are there.

## What to build next

From the 833, each row being what is most worth having once those above it
are there. An automation counts for more the less else it needs.

| | Need it | Load once it is there |
|---|---|---|
| `script.*` actions, so scripts | 289 | 6.7% |
| Templates in an action's data or target | 302 | 11.8% |
| Template conditions | 221 | 14.8% |
| `input_boolean.*` actions, so that helper | 100 | 17.8% |
| `webhook` trigger | 88 | 18.5% |
| `input_text.*` actions | 81 | 27.1% |
| `media_player.*` actions | 54 | 30.7% |
| `choose` | 114 | 31.5% |
| `event_data` in an event trigger | 59 | 33.5% |
| `time_pattern` trigger | 75 | 34.7% |
| `variables`, of the automation | 66 | 36.1% |
| `numeric_state` trigger | 50 | 37.9% |
| `notify.*` actions | 42 | 40.3% |

`if` (63), `repeat` (27) and `wait_template` (18) come well after these, and
an automation that calls `automation.*` does not reach the first thirty.

**So: templates that read other entities' states come first**, for actions
and conditions together. They are wanted by more automations than anything
else, scripts pass templates to their actions too, and neither needs an
integration Marge would have to talk to. Scripts and helpers follow.

In the documentation's examples actions of `notify.*` come first (365), then
templates (263) and the `numeric_state` trigger (147).

## How it is measured, and what that leaves out

    H=directory with the configurations
    oracle/.cache/ha-2026.12.2/venv/bin/python -I tools/corpus/corpus.py \
        NAME=$H/one OTHER=$H/two --markdown documentation=$H/home-assistant.io/source

- Every automation found is first put to Home Assistant's own schema; ten
  documentation examples were refused and left out. The rest go to a release
  build of Marge as an `automations.yaml`.
- Marge gives one reason for each automation it leaves out. To find them
  all, each trigger, condition, action and option is also tried alone.
- "Loads" is not "works": the entities have to exist too, and most of these
  belong to integrations Marge does not have.
- Five people are few, and they are people who publish their configurations:
  one writes scripts for everything, another uses webhooks throughout, and
  one file set is from 2022. Automations made from blueprints (8) are not
  counted. A configuration of one's own is the better guide; give it as one
  more `NAME=directory`.
- The configurations are their authors' and the documentation is licensed
  for non-commercial use, so none of either is kept here. Those measured:
  `CCOSTAN/Home-AssistantConfig` at `4e7eb1a`, `basnijholt/home-assistant-config`
  at `f2275ff`, `bacco007/HomeAssistantConfig` at `6356089`,
  `thejeffreystone/home-assistant-configuration` at `d21bc78`,
  `arsaboo/homeassistant-config` at `2a0376e` and
  `home-assistant/home-assistant.io` at `f13a323`.
