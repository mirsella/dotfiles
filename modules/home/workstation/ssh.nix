{ ... }:
let
  managed = {
    IdentityFile = "~/.ssh/id_mldsa44_ed25519";
    IdentitiesOnly = true;
    HostKeyAlgorithms = "ssh-mldsa44-ed25519";
    User = "mirsella";
  };
  pi = {
    IdentityFile = "~/.ssh/id_ed25519_rpi";
    IdentitiesOnly = true;
    User = "mirsella";
  };
in
{
  programs.ssh.settings = {
    rpi = pi // {
      HostName = "192.168.1.166";
      HostKeyAlias = "[mirsella.mooo.com]:222";
    };
    rpi-wan = pi // {
      HostName = "mirsella.mooo.com";
      Port = 222;
    };
    laptop = managed // {
      HostName = "192.168.1.61";
    };
    main = managed // {
      HostName = "mirsella.mooo.com";
      Port = 2222;
    };
    predator = managed // {
      HostName = "mirsella.mooo.com";
      Port = 22;
    };
  };
}
