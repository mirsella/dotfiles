# The stable Hermes release that flake.lock pins, for version stamping.
{ inputs, lib }:
let
  lock = builtins.fromJSON (builtins.readFile ../flake.lock);
  pinned = lock.nodes.${lock.nodes.${lock.root}.inputs.hermes-agent};
  tag = inputs.hermes-release-stamp.releaseTag or (
    if inputs.hermes-agent.rev == pinned.locked.rev then pinned.original.ref
    else throw "A Hermes flake override needs its release tag in hermes-release-stamp"
  );
in
{
  inherit tag;
  version =
    if builtins.match "v[0-9]+\\.[0-9]+\\.[0-9]+" tag != null then lib.removePrefix "v" tag
    else throw "Expected a stable Hermes release tag, got ${tag}";
}
