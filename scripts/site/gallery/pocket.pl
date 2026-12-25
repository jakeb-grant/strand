# The clip of examples/pocket: scripts/site/gallery.sh pocket
use strict; use warnings; use Kit;
my $part = shift or do { print "day night\n"; exit };
scene("gallery-pocket-$part", "A whole shell in one file, by $part.", "examples/pocket", {
  "session.can_suspend" => T, "session.can_reboot" => T, "session.can_power_off" => T, "system.dark" => F,
  "audio.sink.volume" => $part eq "day" ? 0.55 : 0.6,
});
# the workspace in use, and the window in use on it
sub on { my ($k, $ms) = @_; my $ws = spaces($k)->[$k - 1]; my $w = $ws->{windows}[0];
  step("set workspaces.all " . js(spaces($k)), "set workspaces.focused " . js($ws),
    "set windows.focused " . js({ %$w, focused => T }), "wait $ms") }
if ($part eq "day") {
  on(1, 3000); on(2, 400); on(3, 500);
  step(map { ("set audio.sink.volume $_", "wait 110") } 0.6, 0.65, 0.7, 0.75, 0.8);
  step("wait 800");
  step("toggle shell.menu", "wait 750");      # an app by its name
  key($_, 150) for "m", "u"; step("wait 550");
  key("BackSpace", 90) for 1 .. 2; step("wait 150");
  key("Tab", 60); key("Tab", 200);            # the volume
  key("Left", 35) for 1 .. 20;
  key("Tab", 180); key("Tab", 220); key("Return", 600);    # the networks
  key("Down", 150) for 1 .. 2; step("wait 350");
} else {
  on(3, 3100);
  my $a = note(1, "mail", "Ada Lovelace", "Lunch at noon? The table by the window is free.");
  my $b = note(2, "music", "Slow Water", "The Lanterns", actions => [ { id => "next", label => "Next" }, { id => "stop", label => "Pause" } ]);
  step("set notifications.popups " . js([$a]), "wait 600", "set notifications.popups " . js([ $a, $b ]), "wait 1000");
  step("set system.dark true", "wait 1100", "set notifications.popups []", "wait 400", "toggle shell.menu", "wait 600");
}
