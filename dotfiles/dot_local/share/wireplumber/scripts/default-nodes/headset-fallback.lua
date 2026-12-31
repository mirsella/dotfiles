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

-- outputs used in place of a headset, by node name: serial of the node, whether
-- the user had muted it already, and the timer that will unmute it, if any
muted = {}

function getDevice (node_props)
  local id = node_props["device.id"]
  return id and cutils.get_object_manager ("device"):lookup {
    Constraint { "bound-id", "=", id, type = "gobject" },
  }
end

function isHeadset (node_props)
  local device = getDevice (node_props)
  local form = (device and device.properties or node_props)["device.form-factor"]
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

function setMute (device, route, mute)
  device:set_param ("Route", Pod.Object {
    "Spa:Pod:Object:Param:Route", "Route",
    index = route.index,
    device = route.device,
    props = Pod.Object {
      "Spa:Pod:Object:Param:Props", "Route",
      mute = mute,
    },
    -- The mute is not saved, so that it ends with this session. The unmute is,
    -- because changing the volume of a muted output saves it as muted.
    save = not mute,
  })
end

function muteOutput (name, node_props)
  local output = muted[name]
  if output and output.timer then
    output.timer:destroy ()
    output.timer = nil
  end

  -- already done for this node; if it plays aloud now, the user unmuted it
  local serial = node_props["object.serial"]
  if output and output.serial == serial then
    return
  end

  local device, route = getRoute (node_props)
  if not route then
    log:warning ("cannot mute " .. name .. ": it has no output route")
    return
  end

  local by_user = route.props.properties.mute and (not output or output.by_user)
  muted[name] = { serial = serial, by_user = by_user }
  if not by_user then
    log:notice ("the headset is gone; muting " .. name)
    setMute (device, route, true)
  end
end

function unmuteLater (name)
  local output = muted[name]
  output.timer = output.timer or Core.timeout_add (UNMUTE_MS, function ()
    output.timer = nil
    local node = cutils.get_object_manager ("node"):lookup {
      Constraint { "node.name", "=", name },
    }
    local device, route
    if node then
      device, route = getRoute (node.properties)
    end
    -- without a route it is disconnected: try again when it is back
    if route then
      if output.by_user or not route.props.properties.mute then
        muted[name] = nil
      else
        -- the route reports the unmute a moment later; until then keep the
        -- record, without a serial, so that losing the headset mutes it again
        output.serial = nil
        setMute (device, route, false)
      end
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
    if not private then
      return
    end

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
    local node_props = nil
    for _, props in ipairs (event:get_data ("available-nodes"):parse ()) do
      if props["node.name"] == selected then
        node_props = props
      end
    end
    if not node_props then
      return
    end

    local headset = isHeadset (node_props)
    if headset or selected == getConfiguredSink () then
      private = headset
    end

    local fallback = private and not headset
    if fallback then
      muteOutput (selected, node_props)
    end
    for name in pairs (muted) do
      if not (fallback and name == selected) then
        unmuteLater (name)
      end
    end
  end
}:register ()
