import asyncio, json, websockets
ENT = {
 "climate.living_room": {"s": "off", "a": {"current_temperature": 24.7, "temperature": 11.5, "hvac_action": "off", "target_temp_step": 0.5, "min_temp": 5.0, "max_temp": 25.0}, "lc": 1.0},
 "climate.bedroom": {"s": "heat", "a": {"current_temperature": 23.0, "temperature": 23.0, "hvac_action": "idle", "target_temp_step": 0.5}, "lc": 1.0},
 "light.living_room": {"s": "unavailable", "a": {}},
 "light.hallway": {"s": "unavailable", "a": {}},
 "light.bedroom": {"s": "on", "a": {"brightness": 246, "supported_color_modes": ["brightness"], "color_mode": "brightness"}},
 "script.coffee_machine": {"s": "off", "a": {}},
 "switch.coffee_plug": {"s": "off", "a": {}},
 "weather.forecast_home": {"s": "rainy", "a": {"temperature": 2.1, "humidity": 79}},
}
async def h(ws):
    await ws.send(json.dumps({"type": "auth_required", "ha_version": "2026.12.0"}))
    m = json.loads(await ws.recv())
    if m.get("access_token") != "good":
        await ws.send(json.dumps({"type": "auth_invalid", "message": "Invalid access token"})); return
    await ws.send(json.dumps({"type": "auth_ok", "ha_version": "2026.12.0"}))
    async for raw in ws:
        m = json.loads(raw); print("RX", m, flush=True)
        t = m.get("type")
        if t == "subscribe_entities":
            await ws.send(json.dumps({"id": m["id"], "type": "result", "success": True, "result": None}))
            await ws.send(json.dumps({"id": m["id"], "type": "event", "event": {"a": {k: v for k, v in ENT.items() if k in m["entity_ids"]}}}))
            await asyncio.sleep(0.5)
            await ws.send(json.dumps({"id": m["id"], "type": "event", "event": {"c": {"climate.bedroom": {"+": {"a": {"hvac_action": "heating", "current_temperature": 21.5}}}, "light.hallway": {"+": {"s": "on", "a": {"brightness": 128, "supported_color_modes": ["brightness"]}}}}}}))
        elif t == "weather/subscribe_forecast":
            await ws.send(json.dumps({"id": m["id"], "type": "result", "success": True, "result": None}))
            await ws.send(json.dumps({"id": m["id"], "type": "event", "event": {"type": "daily", "forecast": [
                {"datetime": "2026-12-08T11:00:00+00:00", "condition": "rainy", "temperature": 4.0, "templow": 1.0},
                {"datetime": "2026-12-09T11:00:00+00:00", "condition": "partlycloudy", "temperature": 3.0, "templow": -1.0},
                {"datetime": "2026-12-10T11:00:00+00:00", "condition": "snowy", "temperature": 1.0, "templow": -3.0}]}}))
        elif t == "ping":
            await ws.send(json.dumps({"id": m["id"], "type": "pong"}))
        elif t == "call_service" and m.get("service") == "get_events":
            ev = [
              {"start": "2026-12-08T09:00:00+01:00", "end": "2026-12-08T17:00:00+01:00", "summary": "Work"},
              {"start": "2026-12-09T13:00:00+01:00", "end": "2026-12-09T21:30:00+01:00", "summary": "Late shift"},
              {"start": "2026-12-09", "end": "2026-12-10", "summary": "Public holiday"},
              {"start": "2026-12-09T08:00:00+01:00", "end": "2026-12-09T08:30:00+01:00", "summary": "Dentist"},
              {"start": "2026-12-10T13:00:00+01:00", "end": "2026-12-10T21:30:00+01:00", "summary": "Late shift"},
              {"start": "2026-12-11T06:00:00+01:00", "end": "2026-12-11T14:30:00+01:00", "summary": "Early shift"},
              {"start": "2026-12-12", "end": "2026-12-14", "summary": "Day off"},
              {"start": "2026-12-15T09:00:00+01:00", "end": "2026-12-15T17:00:00+01:00", "summary": "Work"},
              {"start": "2026-12-16T22:00:00+01:00", "end": "2026-12-17T06:00:00+01:00", "summary": "Night shift"},
              {"start": "2026-12-23", "end": "2026-12-25", "summary": "Holiday"},
              {"start": "2026-12-25", "end": "2026-12-26", "summary": "Christmas Day"},
              {"start": "2026-12-03T13:00:00+01:00", "end": "2026-12-03T21:30:00+01:00", "summary": "Late shift"},
              {"start": "2026-12-03T09:00:00+01:00", "end": "2026-12-03T10:00:00+01:00", "summary": "Meeting"},
              {"start": "2026-12-03T22:00:00+01:00", "end": "2026-12-03T23:00:00+01:00", "summary": "Phone call"},
            ]
            ids = m["target"]["entity_id"].split(",")
            await ws.send(json.dumps({"id": m["id"], "type": "result", "success": True, "result": {"context": {}, "response": {ids[0]: {"events": ev}}}}))
        elif t == "call_service":
            await ws.send(json.dumps({"id": m["id"], "type": "result", "success": True, "result": {"context": {}}}))
async def main():
    async with websockets.serve(h, "127.0.0.1", 8765):
        await asyncio.Future()
asyncio.run(main())
