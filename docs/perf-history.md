# Marge load-test history

Marge's own figures after each change that touched the message path, so the
cost of every feature is visible. Appended by `scripts/perf.sh --label "..."`.
Memory is comparable between machines; CPU and time are not, so compare those
only between rows recorded on the same machine, and not to judge a change:
`scripts/perf-pair.sh` runs the old and new builds in turn for that. The Home Assistant column is
the same load on the same machine in the same run, for scale.

| date | change | load | idle MB | loaded MB | peak MB | discovery s | CPU for readings s | GET states ms | HA peak MB | HA CPU s |
|---|---|---|---|---|---|---|---|---|---|---|
| 2026-12-17 | lights, switches and service calls | 500x20 | 5.9 | 11.5 | 12.6 | 0.108 | 0.2 | 2.76 | 317.2 | 0.82 |
| 2026-12-17 | automation engine | 500x20 | 5.9 | 11.7 | 12.9 | 0.113 | 0.21 | 2.46 | 315.9 | 0.84 |
| 2026-12-17 | numeric, enum and timestamp sensors | 500x20 | 5.9 | 11.8 | 13.0 | 0.108 | 0.19 | 2.18 | 317.8 | 0.74 |
| 2026-12-17 | Zigbee2MQTT-shaped discovery | 500x20 | 5.9 | 12.4 | 13.5 | 0.115 | 0.23 | 2.79 | 318.7 | 0.78 |
| 2026-12-17 | colour lights | 500x20 | 6.1 | 13.0 | 14.2 | 0.115 | 0.24 | 2.75 | 320.1 | 0.8 |
| 2026-12-18 | basic-schema lights | 500x20 | 6.4 | 13.2 | 14.6 | 0.126 | 0.21 | 2.55 | 316.5 | 0.87 |
| 2026-12-18 | automation runs interleave as on the oracle; MQTT calls split into begin and resume | 500x20 | 6.5 | 12.8 | 13.9 | 0.132 | 0.38 | 4.8 | 320.9 | 1.47 |
| 2026-12-18 | per-domain entity types | 500x20 | 6.6 | 12.6 | 13.7 | 0.125 | 0.38 | 3.52 | 317.7 | 1.04 |
| 2026-12-19 | persistence and restart | 500x20 | 6.8 | 13.4 | 15.2 | 0.124 | 0.27 | 2.93 | 319.5 | 1.01 |
| 2026-12-19 | injected clock and context ids | 500x20 | 6.7 | 13.4 | 16.4 | 0.092 | 0.29 | 2.49 | 318.6 | 0.87 |
| 2026-12-20 | storage off the message path; outbound barrier | 500x20 | 6.9 | 13.6 | 15.6 | 0.135 | 0.35 | 4.02 | 318.3 | 1.5 |
| 2026-12-20 | automation engine in the core | 500x20 | 6.8 | 13.5 | 15.5 | 0.092 | 0.42 | 3.82 | 318.6 | 0.92 |
| 2026-12-20 | MQTT login, TLS (rustls), last will | 500x20 | 7.5 | 14.1 | 15.2 | 0.136 | 0.33 | 2.8 | 318.1 | 1.04 |
| 2026-12-20 | TCP_NODELAY; registry saved as HA does | 500x20 | 7.5 | 14.0 | 15.5 | 0.046 | 0.28 | 2.96 | 319.9 | 1.11 |
| 2026-12-20 | Platform::Assumed in place of the two slots | 500x20 | 7.3 | 14.1 | 15.1 | 0.045 | 0.25 | 2.62 | 317.5 | 1.06 |
| 2026-12-20 | tracing for logs | 500x20 | 7.7 | 14.5 | 15.6 | 0.049 | 0.28 | 2.67 | 316.7 | 1.14 |
| 2026-12-21 | event cap per iteration; yield | 500x20 | 8.1 | 14.7 | 16.2 | 0.06 | 0.3 | 3.33 | 316.9 | 1.17 |
| 2026-12-21 | stop deadline; registry staged per burst | 500x20 | 7.9 | 19.0 | 19.4 | 0.066 | 0.31 | 3.46 | 318.6 | 1.15 |
| 2026-12-21 | rerun: stop deadline | 500x20 | 8.0 | 20.6 | 20.6 | 0.067 | 0.3 | 3.25 | 317.4 | 1.11 |
| 2026-12-21 | registry staged at most once a second | 500x20 | 8.0 | 14.6 | 16.0 | 0.062 | 0.32 | 3.41 | 317.2 | 1.11 |
| 2026-12-21 | automation ids as the oracle; state triggers on automations | 500x20 | 7.9 | 14.6 | 16.7 | 0.063 | 0.3 | 3.42 | 319.0 | 1.12 |
| 2026-12-21 | template output capped at 2 MiB | 500x20 | 8.4 | 14.9 | 17.7 | 0.097 | 0.39 | 4.19 | 319.4 | 1.29 |
| 2026-12-21 | rerun: template output cap | 500x20 | 8.2 | 14.8 | 16.8 | 0.075 | 0.38 | 4.13 | 317.1 | 1.2 |
| 2026-12-21 | dropped commands fail their call | 500x20 | 8.2 | 14.9 | 17.8 | 0.06 | 0.31 | 3.42 | 319.4 | 1.12 |
| 2026-12-21 | automation delays: timer heap, task sleeps until next due | 500x20 | 8.1 | 14.8 | 17.5 | 0.044 | 0.31 | 2.96 | 321.3 | 0.89 |
| 2026-12-22 | for: on state triggers, holds on the timer heap | 500x20 | 8.3 | 14.8 | 16.6 | 0.067 | 0.38 | 4.75 | 316.9 | 1.19 |
| 2026-12-22 | rerun: for: on state triggers | 500x20 | 8.4 | 14.9 | 18.1 | 0.068 | 0.36 | 3.58 | 319.3 | 1.48 |
| 2026-12-24 | moving the test clock wakes the automation task | 500x20 | 8.4 | 15.0 | 16.4 | 0.094 | 0.33 | 3.66 | 317.6 | 1.12 |
| 2026-12-24 | time triggers on the timer heap | 500x20 | 8.4 | 15.0 | 17.0 | 0.057 | 0.32 | 2.45 | 317.5 | 1.17 |
| 2026-12-24 | time zones; YAML reader on libyaml | 500x20 | 9.9 | 16.7 | 18.4 | 0.107 | 0.64 | 7.57 | 316.7 | 2.02 |
| 2026-12-24 | time zones on jiff | 500x20 | 8.5 | 15.1 | 17.0 | 0.072 | 0.54 | 5.69 | 318.2 | 1.76 |
| 2026-12-24 | rerun: time zones on jiff | 500x20 | 8.2 | 14.8 | 16.9 | 0.102 | 0.53 | 4.85 | 316.3 | 1.86 |
| 2026-12-25 | states written straight to JSON | 500x20 | 8.4 | 15.2 | 16.5 | 0.047 | 0.28 | 1.59 | 316.8 | 1.09 |
| 2026-12-26 | templates in automations, mqtt.publish | 500x20 | 8.3 | 14.9 | 16.6 | 0.058 | 0.25 | 1.88 | 318.0 | 0.93 |
| 2026-12-26 | templates in automations, mqtt.publish (repeat) | 500x20 | 8.6 | 15.0 | 16.4 | 0.051 | 0.24 | 1.55 | 315.8 | 0.96 |
| 2026-12-31 | milestones 1-6 (automations, scripts, mqtt button/fan/cover/climate) | 500x20 | 9.9 | 16.6 | 17.8 | 0.066 | 0.3 | 2.35 | 295.5 | 1.16 |
| 2026-12-31 | Milestone 7: homeassistant services and scenes | 500x20 | 10.1 | 16.8 | 18.3 | 0.064 | 0.28 | 2.26 | 295.5 | 1.15 |
| 2027-01-01 | Milestone 4: input helpers (boolean, text, number, select, datetime) | 500x20 | 10.5 | 17.4 | 19.5 | 0.106 | 0.23 | 2.23 | 296.5 | 1.06 |
| 2027-01-01 | Milestone 8: MQTT force_update/encoding and clippy cleanup | 500x20 | 10.5 | 18.1 | 19.3 | 0.048 | 0.25 | 2.35 | 296.8 | 1.03 |
| 2027-01-01 | Milestone 8: MQTT force_update/encoding and clippy cleanup (repeat) | 500x20 | 10.6 | 18.2 | 19.6 | 0.052 | 0.24 | 2.23 | 248.9 | 0.97 |
