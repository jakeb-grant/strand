# The island shell (examples/island) in use: scripts/site/gallery.sh island
use strict; use warnings; use Kit;
my $part = shift or print("desk launcher pages themes\n"), exit;
scene("gallery-island-$part", "The gallery's island: the launcher and what it says grow out of one small shape.", "examples/island");
step("set themes.look.theme Gruvbox", "set themes.look.wallpaper $ROOT/target/gallery/back.png", "wait 2600", "wait 400");
if ($part eq "desk") {
  step("mark workspaces", map { ("set workspaces.all " . js(spaces($_)), "wait 600") } 2, 3, 1);
  step("mark volume", map({ ("set audio.sink.volume $_", "wait 160") } 0.6, 0.7, 0.8), "wait 1800");
  step("mark note", "set notifications.popups " . js([note(1, "mail", "Ada Lovelace", "Lunch at noon? The table by the window is free.")]),
    "wait 1700", "set notifications.popups []", "wait 700");
} elsif ($part eq "launcher") {
  step("mark launcher", "toggle launcher.open", "wait 1100", "set launcher.query f", "wait 180", "set launcher.query fi", "wait 1100");
  key("escape", 250); key("escape", 700);
} elsif ($part eq "pages") {
  step("mark pages", "toggle launcher.open", "wait 600");
  key("w +alt", 1500); key("n +alt", 1300); key("escape", 250); key("escape", 700);
} else {
  step("mark themes", "toggle launcher.open", "wait 600");
  key("t +alt", 1000); key("Up", 900); key("Up", 900); key("Up", 1100); key("escape", 500); key("escape", 800);
}
