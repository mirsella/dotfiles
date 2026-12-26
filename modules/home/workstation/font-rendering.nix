let
  # FreeType pairs stem width with extra thickness, in thousandths of a pixel.
  # A 1 px stroke gains 0.15 px, tapering to zero for thicker strokes.
  curve = "500,200,1000,150,1667,100,2333,0";
  darkening = driver: "${driver}:no-stem-darkening=0 ${driver}:darkening-parameters=${curve}";
in
{
  # Grayscale avoids color fringes on main's rotated screen and when scaling.
  programs.plasma.configFile.kdeglobals.General = {
    XftAntialias = true;
    XftHintStyle = "hintslight";
    XftSubPixel = "none";
  };

  # Fontconfig reads each file once, normally conf.d before fonts.conf.
  # Include main's fonts.conf early so only its RGB setting is overridden.
  xdg.configFile."fontconfig/conf.d/60-rendering.conf".text = ''
    <?xml version="1.0"?>
    <!DOCTYPE fontconfig SYSTEM "urn:fontconfig:fonts.dtd">
    <fontconfig>
      <include ignore_missing="yes" prefix="xdg">fontconfig/fonts.conf</include>
      <match target="font">
        <edit name="rgba" mode="assign"><const>none</const></edit>
      </match>
    </fontconfig>
  '';

  # Override main's stronger /etc/environment defaults before Plasma imports
  # the session into D-Bus and systemd in 10-systemd-session-environment.sh.
  xdg.configFile."plasma-workspace/env/09-freetype.sh" = {
    executable = true;
    text = ''
      #!/bin/sh
      export FREETYPE_PROPERTIES="${darkening "autofitter"} ${darkening "cff"}"
    '';
  };
}
