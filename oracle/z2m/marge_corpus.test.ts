// Dumps every Home Assistant discovery payload Zigbee2MQTT publishes for its
// mock device set, for Marge's corpus. Setup copied from homeassistant.test.ts.
// biome-ignore assist/source/organizeImports: import mocks first
import {afterAll, beforeAll, it, vi} from "vitest";
import * as data from "../mocks/data";
import {mockMQTTPublishAsync} from "../mocks/mqtt";
import * as mockSleep from "../mocks/sleep";
import {flushPromises} from "../mocks/utils";
import {devices} from "../mocks/zigbeeHerdsman";

import {writeFileSync} from "node:fs";
import {Controller} from "../../lib/controller";
import HomeAssistant from "../../lib/extension/homeassistant";
import * as settings from "../../lib/util/settings";

let controller: Controller;

beforeAll(async () => {
    vi.useFakeTimers();
    settings.set(["homeassistant"], {enabled: true});
    data.writeDefaultConfiguration();
    settings.reRead();
    data.writeEmptyState();
    mockMQTTPublishAsync.mockClear();
    mockSleep.mock();
    controller = new Controller(vi.fn(), vi.fn());
    await controller.start();
});

afterAll(async () => {
    mockSleep.restore();
    await controller?.stop();
    await flushPromises();
    vi.useRealTimers();
});

it("dumps discovery payloads", async () => {
    data.writeDefaultConfiguration();
    settings.reRead();
    settings.set(["homeassistant"], {enabled: true});
    data.writeEmptyState();
    // @ts-expect-error private
    controller.state.load();
    await controller.removeExtension(controller.getExtension("HomeAssistant")!);
    mockMQTTPublishAsync.mockClear();
    await controller.addExtension(new HomeAssistant(...controller.extensionArgs));
    await vi.runOnlyPendingTimersAsync();
    await flushPromises();
    const out: {topic: string; payload: unknown}[] = [];
    for (const [topic, payload] of mockMQTTPublishAsync.mock.calls) {
        if (typeof topic === "string" && topic.startsWith("homeassistant/") && topic.endsWith("/config") && payload) {
            out.push({topic, payload: JSON.parse(payload as string)});
        }
    }
    const models: Record<string, string> = {};
    for (const [name, d] of Object.entries(devices)) {
        models[name] = (d as {modelID?: string}).modelID ?? "";
    }
    writeFileSync(process.env.CORPUS_OUT!, JSON.stringify({devices: Object.keys(models).length, discovery: out}, null, 1));
});
