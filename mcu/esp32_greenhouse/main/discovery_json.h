/*
 * Zero-malloc Home Assistant MQTT Discovery & State Resync publisher.
 *
 * Emits standard HA MQTT Discovery JSON payloads so the standalone ESP32-C3/C6
 * greenhouse automatically appears as a native device in Home Assistant / Marge
 * whenever an upstream MQTT broker is reachable — with zero impact on local
 * autonomous Forth operation when offline.
 */
#ifndef MARGE_ESP32_DISCOVERY_JSON_H
#define MARGE_ESP32_DISCOVERY_JSON_H

#include <stdbool.h>
#include "greenhouse_app.h"

/* Publish HA MQTT Discovery configs for all greenhouse entities + full state snapshot. */
void gh_publish_ha_discovery(const GhApp *app);

/* Publish current live states for all greenhouse entities to upstream MQTT. */
void gh_publish_all_states(const GhApp *app);

/* Publish one entity's state update if upstream is connected. */
void gh_publish_entity_state(const GhApp *app, const char *entity_id, const char *state);

#endif /* MARGE_ESP32_DISCOVERY_JSON_H */
