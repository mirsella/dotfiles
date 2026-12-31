-- Keep sound private when the headset it plays on fails or disconnects: move it
-- to another headset if there is one, otherwise to the next output, muted.
--
-- WirePlumber's own device.routes.mute-on-bluetooth-playback-removed ignores an
-- output that fails but stays listed, and never unmutes.

-- Streams leave an output a moment after it stops being the default one, so wait
-- before unmuting it.
UNMUTE_MS = 2000

cutils = require ("common-utils")
log = Log.open_topic ("s-default-nodes")

-- whether sound last played on a headset, and no other output was chosen since
private = false

-- outputs muted here, by node name: node properties, saved flag of the route,
-- and the timer that will unmute it, if any
muted = {}

function getDevice (node_props)
  local id = node_props["device.id"]
  return id and cutils.get_object_manager ("device"):lookup {
    Constraint { "bound-id", "=", id, type = "gobject" },
  }
end

function isHeadset (node_props)
  local device = getDevice (node_props)
  local form = node_props["device.form-factor"]
      or (device and device.properties["device.form-factor"])
  return form == "headset" or form == "headphone"
end

function getConfiguredSink ()
  local metadata = cutils.get_default_metadata_object ()
  local value = metadata and metadata:find (0, "default.configured.audio.sink")
  return value and Json.Raw (value):parse ().name
end

function getRoute (node_props)
  local device = getDevice (node_props)
  if device then
    for p in device:iterate_params ("Route") do
      local route = cutils.parseParam (p, "Route")
      if route and route.direction == "Output"
          and route.device == tonumber (node_props["card.profile.device"]) then
        return device, route
      end
    end
  end
end

function setMute (device, route, mute, save)
  device:set_param ("Route", Pod.Object {
    "Spa:Pod:Object:Param:Route", "Route",
    index = route.index,
    device = route.device,
    props = Pod.Object {
      "Spa:Pod:Object:Param:Props", "Route",
      mute = mute,
    },
    save = save,
  })
end

function muteOutput (name, node_props)
  if muted[name] then
    if muted[name].timer then
      muted[name].timer:destroy ()
      muted[name].timer = nil
    end
    return
  end

  local device, route = getRoute (node_props)
  if not route then
    log:warning ("cannot mute " .. name .. ": it has no output route")
    return
  end
  if route.props.properties.mute then
    return
  end

  log:notice ("the headset is gone; muting " .. name)
  -- not saved, so that it does not outlive this session
  setMute (device, route, true, false)
  muted[name] = { props = node_props, save = route.save }
end

function unmuteLater (name)
  local output = muted[name]
  output.timer = output.timer or Core.timeout_add (UNMUTE_MS, function ()
    muted[name] = nil
    local device, route = getRoute (output.props)
    if route then
      setMute (device, route, false, output.save)
    end
    return false
  end)
end

SimpleEventHook {
  name = "default-nodes/prefer-headset",
  after = "default-nodes/skip-failed-output",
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
    local configured = getConfiguredSink ()
    local headsets = {}
    for _, props in ipairs (event:get_data ("available-nodes"):parse ()) do
      if props["node.name"] == configured then
        return
      elseif isHeadset (props) then
        table.insert (headsets, Json.Object (props))
      end
    end

    if #headsets > 0 then
      event:set_data ("available-nodes", Json.Array (headsets))
    end
  end
}:register ()

SimpleEventHook {
  name = "default-nodes/mute-headset-fallback",
  after = { "default-nodes/find-selected-default-node",
            "default-nodes/find-stored-default-node",
            "default-nodes/find-best-default-node" },
  before = "default-nodes/apply-default-node",
  interests = {
    EventInterest {
      Constraint { "event.type", "=", "select-default-node" },
      Constraint { "default-node.type", "=", "audio.sink" },
    },
  },
  execute = function (event)
    local selected = event:get_data ("selected-node")
    local fallback = nil

    for _, props in ipairs (event:get_data ("available-nodes"):parse ()) do
      if props["node.name"] == selected then
        if isHeadset (props) then
          private = true
        elseif selected == getConfiguredSink () then
          private = false
        elseif private then
          fallback = selected
          muteOutput (selected, props)
        end
      end
    end

    if selected then
      for name in pairs (muted) do
        if name ~= fallback then
          unmuteLater (name)
        end
      end
    end
  end
}:register ()
