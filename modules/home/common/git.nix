{ ... }:
{
  programs.git = {
    enable = true;
    settings = {
      user.name = "mirsella";
      user.email = "mirsella@protonmail.com";
      init.defaultBranch = "main";
      pull.rebase = true;
      push.autoSetupRemote = true;
      core = {
        excludesfile = "~/.config/git/ignore";
        attributesfile = "~/.config/git/attributes";
        editor = "nvim";
        pager = "delta";
      };
      filter.lfs = {
        required = true;
        clean = "git-lfs clean -- %f";
        smudge = "git-lfs smudge -- %f";
        process = "git-lfs filter-process";
      };
      merge = {
        conflictStyle = "zdiff3";
        tool = "diffview";
      };
      mergetool = {
        prompt = false;
        keepBackup = false;
      };
      "mergetool \"diffview\"".cmd = ''nvim -n -c "DiffEditor $left $right $output"'';
      "merge \"mergiraf\"" = {
        name = "mergiraf";
        driver = "mergiraf merge --timeout 30000 --git %O %A %B -s %S -x %X -y %Y -p %P -l %L";
      };
      # .gitattributes in the dotfiles selects this for Chezmoi's app settings.
      "merge \"settings\"" = {
        name = "three-way merge of JSON settings";
        driver = "host-tools merge-settings %O %A %B";
      };
      diff.external = "difft";
      delta = {
        navigate = true;
        line-numbers = true;
        side-by-side = true;
      };
      interactive.diffFilter = "delta --color-only";
    };
  };
}
