-- When a Bluetooth headset's connection fails, its output goes into error and
-- is then suspended. If the one restart after that fails too, nothing tries
-- again: streams stay linked to it, silent and stalled. A stalled Zen call keeps
-- every video frame it receives, which can fill the graphics memory and the swap
-- within minutes.
--
-- So leave a failed output out of the default choice for a while. Streams move
-- to the next output, then come back, which starts the failed one again.

-- An output also fails just before it is removed, when a headset is switched off
-- or changes profile. Leave those alone: WirePlumber pauses the players of a
-- removed output, but only if they are still linked to it.
REMOVAL_MS = 500

-- Links to a failed output are refused until it is suspended, after 5 s, and
-- PipeWire refuses a Bluetooth connection that fails 3 times less than 6 s apart.
RETRY_MS = 7000

log = Log.open_topic ("s-default-nodes")

-- pending retry of each failed output, by node name
failed = {}

SimpleEventHook {
  name = "default-nodes/output-failed",
  interests = {
    EventInterest {
      Constraint { "event.type", "=", "node-state-changed" },
      Constraint { "event.subject.new-state", "=", "error" },
      Constraint { "media.class", "=", "Audio/Sink" },
    },
  },
  execute = function (event)
    local source = event:get_source ()
    local node = event:get_subject ()
    local name = event:get_properties () ["node.name"]

    Core.timeout_add (REMOVAL_MS, function ()
      if (node:get_active_features () & Feature.Proxy.BOUND) == 0 then
        return false
      end

      log:warning ("output " .. name .. " failed; trying it again in "
          .. RETRY_MS .. " ms")

      if failed[name] then
        failed[name]:destroy ()
      end
      failed[name] = Core.timeout_add (RETRY_MS, function ()
        failed[name] = nil
        source:call ("schedule-rescan", "default-nodes")
        return false
      end)
      source:call ("schedule-rescan", "default-nodes")
      return false
    end)
  end
}:register ()

SimpleEventHook {
  name = "default-nodes/skip-failed-output",
  before = { "default-nodes/find-selected-default-node",
             "default-nodes/find-stored-default-node",
             "default-nodes/find-best-default-node" },
  interests = {
    EventInterest {
      Constraint { "event.type", "=", "select-default-node" },
      Constraint { "default-node.type", "=", "audio.sink" },
    },
  },
  execute = function (event)
    if next (failed) == nil then
      return
    end

    local working = {}
    for _, props in ipairs (event:get_data ("available-nodes"):parse ()) do
      if not failed[props["node.name"]] then
        table.insert (working, Json.Object (props))
      end
    end

    -- with no other output, keep the failed one rather than none
    if #working > 0 then
      event:set_data ("available-nodes", Json.Array (working))
    end
  end
}:register ()
