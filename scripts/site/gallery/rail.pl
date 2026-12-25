# The clip of examples/rail: scripts/site/gallery.sh rail. The parts of the clip are
# the first list; the second is the states a shell has to hold up in, filmed only when
# named (scripts/site/gallery.sh rail nine bare ...).
use strict; use warnings; use Kit;
my @clip = qw(strip drawer palette cards);
my %also = map { $_ => 1 } qw(nine bare two right placed pages acts);
my $part = shift or do { print "@clip\n"; exit };

my ($W, $H) = (1280, 720);
# a scrolling window has no place in niri's answer, so these have none
my $k = 0;
sub tile { my ($a, $title, $ws, %more) = @_;
  my $w = win($a, $title, $ws, 0, 0, 0, 0, 0); $w->{rect} = undef; $w->{id} = "t" . ++$k; +{ %$w, %more } }
my @wins = (
  tile("edit", "rail.strand - strand", 1), tile("term", "strand watch", 1), tile("web", "Strand: a guided tour", 1),
  tile("file", "Pictures", 1), tile("web", "Wayland protocols", 2), tile("term", "notes", 2),
  tile("mail", "Inbox", 3), tile("music", "Library", 4));
my $names = 5; my $screen = "DP-1";
# workspace `on` in use and window `f` focused, as the compositor would say it
sub now { my ($on, $f) = @_;
  $_->{focused} = $_->{id} eq $f ? T : F for @wins;
  my ($w) = grep { $_->{id} eq $f } @wins;
  my @ws = map { my $n = $_; my @in = grep { $_->{workspace} == $n } @wins;
    { id => $n, name => "$n", focused => $n == $on ? T : F, active => $n == $on ? T : F, occupied => @in ? T : F, urgent => F,
      screen => $screen, windows => \@in } } 1 .. $names;
  step("set windows.all " . js(\@wins), "set workspaces.all " . js(\@ws), "set workspaces.focused " . js($ws[$on - 1]),
    "set windows.focused " . js($w)) }
sub stream { my ($id, $a, $v) = @_;
  { id => $id, app => $APP{$a}{name}, icon => $APP{$a}{icon}, direction => "output", volume => $v, muted => F, device => undef } }
sub sink { my ($id, $d, $on) = @_;
  { id => $id, name => "out$id", description => $d, volume => 0.55, muted => F, icon => "", default => $on, profiles => [], ports => [] } }
sub device { my ($n, $icon, $on, $b) = @_;
  { address => "02:00:00:00:00:0" . length($n), name => $n, connected => $on, battery => $b, icon => $icon, connecting => F, disconnecting => F } }

my %svc = ("system.dark" => T, "system.hostname" => "meadow", "session.can_suspend" => T, "session.can_reboot" => T, "session.can_power_off" => T,
  "media.playing" => T, "media.album" => "Low Tide", "media.art" => "$ROOT/target/gallery/rail-art.png", "media.can_next" => T, "media.can_previous" => T, "media.can_seek" => T,
  "power.available" => T, "power.profile" => "balanced");
my %head;
if ($part eq "bare") {
  %svc = (%svc, "battery.present" => F, "network.wifi_present" => F, "network.wifi" => F, "network.connected" => F,
    "bluetooth.available" => F, "brightness.available" => F, "media.playing" => F, "power.available" => F);
}
if ($part eq "two") { $head{screens} = undef }
if ($part eq "two") {
  # two monitors side by side
  my $out = "";
  { local *STDOUT; open STDOUT, ">", \$out; scene("gallery-rail-$part", "The rail on two monitors.", "examples/rail", \%svc); }
  $out =~ s/^screen = .*$/screens = [ { width = 1280, height = 720, scale = 1, name = "DP-1", x = 0, y = 0 }, { width = 1080, height = 1920, scale = 1, name = "DP-2", x = 1280, y = 0 } ]/m;
  print $out;
} else {
  scene("gallery-rail-$part", "The rail: its $part.", "examples/rail", \%svc);
}
step("set rail.prefs.wallpaper $ROOT/target/gallery/back.png",
  "set audio.streams " . js([stream(1, "music", 0.8), stream(2, "web", 0.45)]),
  "set power.profiles " . js($part eq "bare" ? [] : ["power_saver", "balanced", "performance"]),
  "set audio.sinks " . js([sink(1, "Desk speakers", T), sink(2, "Headphones", F)]),
  "set bluetooth.devices " . js([device("Headphones", "audio-headphones", T, 0.7), device("Mouse", "input-mouse", F, undef)]));

step("set media.title null", "set media.artist null", "set network.ssid null") if $part eq "bare";
if ($part eq "strip") {
  # the focus along the windows, a click on the map, another workspace, a look at one
  now(1, "t1"); step("wait 2600", "wait 200");
  now(1, "t2"); step("wait 330"); now(1, "t3"); step("wait 330"); now(1, "t4"); step("glide 200,200 -> 30,59 over 420 on bar", "wait 120", "click 30,59 on bar");
  now(1, "t1"); step("wait 400", "glide 30,59 -> 90,240 over 200 on bar", "leave");
  now(2, "t5"); step("wait 360"); now(3, "t7"); step("wait 360"); now(1, "t1"); step("wait 300");
  step("glide 200,150 -> 28,26 over 300 on bar", "wait 1050", "leave", "wait 350");
} elsif ($part eq "drawer") {
  # pointed at from one page to the next, then kept open and driven by keys
  now(1, "t1"); step("wait 2600", "wait 200");
  step("glide 200,420 -> 28,474 over 280 on bar", "wait 850", "glide 28,474 -> 28,546 over 260 on bar", "wait 650");
  step("click 28,546 on bar", "wait 100", "focus #pane", "wait 60", "leave"); key("Down", 260);
  key("Tab", 650); key("Right", 110); key("Right", 110); key("Right", 110); key("Right", 350); key("Tab", 750); key("Escape", 300);
} elsif ($part eq "palette") {
  now(1, "t1"); step("wait 2600", "wait 200", "toggle rail.palette", "wait 550");
  step("set finder.query w", "wait 110", "set finder.query wo", "wait 110", "set finder.query wor", "wait 500"); key("Down", 220); key("Down", 380);
  step("set finder.query \"\"", "wait 200", "set finder.query l", "wait 110", "set finder.query li", "wait 110", "set finder.query lig", "wait 110", "set finder.query ligh", "wait 400"); key("Return", 700);
} elsif ($part eq "cards") {
  step("set rail.prefs.look light"); now(1, "t1"); step("wait 2600", "wait 300");
  my $a = note(1, "mail", "Ada Lovelace", "Lunch at noon? The table by the window is free.");
  my $b = note(2, "file", "Pictures", "Forty photos copied.", actions => [{ id => "open", label => "Open folder" }, { id => "later", label => "Later" }]);
  step("set notifications.popups " . js([$a]), "set notifications.count 1", "wait 700");
  step("set notifications.popups " . js([$a, $b]), "set notifications.count 2", "wait 1050");
  step("set notifications.popups " . js([$b]), "wait 400", "set notifications.popups []", "wait 300");
  for my $v (0.6, 0.65, 0.7, 0.75, 0.8) { step("set audio.sink.volume $v", "wait 120") }
  step("wait 500");
} elsif ($part eq "pages") {
  # every page from the keyboard: what is selected, a level moved, a workspace looked at
  now(1, "t1"); step("wait 2600", "wait 300", "set drawer.go sound", "wait 700");
  key("Down", 200); key("Up", 200); key("Right", 200); key("Down", 100); key("Down", 100); key("Return", 200); key("Down", 300); key("Left", 500);
  step("set drawer.go networks", "wait 700"); key("Down", 200); key("Down", 200); key("Down", 200); key("Down", 200); key("Return", 500); step("type 8", "wait 400"); key("escape", 500);
  step("set drawer.go machine", "wait 700"); key("Down", 200); key("Down", 200); key("Right", 500); key("End", 200); key("Return", 600);
  step("set drawer.go spaces", "wait 700"); key("Down", 200); key("Down +shift", 700); key("Return", 700);
} elsif ($part eq "nine") {
  # twelve windows on one workspace, long names, nine workspaces, one that wants you
  $names = 9; my @a = qw(edit term web file mail music);
  @wins = ((map { tile($a[$_ % 6], "A long window title that goes on well past the edge of anything, number " . ($_ + 1), 1) } 0 .. 11),
    (map { tile($a[$_ % 6], "Window on $_", $_, $_ == 6 ? (urgent => T) : ()) } 2 .. 8));
  $k = 0; $_->{id} = "t" . ++$k for @wins;
  now(1, "t2"); step("wait 2600", "wait 600"); now(1, "t12"); step("wait 700"); now(1, "t6"); step("wait 700", "toggle drawer.open", "wait 900"); key("End", 500);
  step("set notifications.all " . js([ map { note($_, $_ % 2 ? "mail" : "web", "A summary long enough to be cut somewhere along the line, $_", "And a body that says rather more than fits on the lines a card has for it, so it has to be cut in the end, whatever it was going to say.") } 1 .. 14 ]),
    "set notifications.count 14", "set drawer.go notes", "wait 900");
  key("Down", 100); key("Down", 300);
} elsif ($part eq "bare") {
  # a desktop with no battery, no wifi, no Bluetooth, nothing playing, an empty workspace
  @wins = (); step("set windows.all []", "set workspaces.all " . js([ { id => 1, name => "1", focused => T, active => T, occupied => F, urgent => F, screen => $screen, windows => [] } ]),
    "set audio.streams []", "set audio.sinks " . js([sink(1, "Built-in audio", T)]), "wait 2600", "wait 300");
  for my $p (qw(spaces notes player networks sound machine)) { step("set drawer.page $p", "set drawer.open true", "wait 900") }
} elsif ($part eq "placed") {
  # a compositor that says where each window is (Hyprland, sway)
  @wins = @WINS; $_->{id} =~ s/^w/t/ for @wins; now(1, "t1"); step("wait 2600", "wait 300"); now(1, "t2"); step("wait 500"); now(3, "t5"); step("wait 700");
} elsif ($part eq "right") {
  now(1, "t1"); step("set rail.prefs.side right", "set rail.prefs.look light", "set rail.prefs.accent #2f6fde", "wait 2600", "wait 300", "set drawer.go player", "wait 1000", "set rail.prefs.accent #f2a45c", "set drawer.go sound", "wait 900", "set drawer.open false", "wait 500");
  step("set notifications.popups " . js([ note(1, "mail", "Ada Lovelace", "Lunch at noon?"), note(2, "term", "Disk almost full", "4 GB left on /home.", urgency => "critical") ]), "wait 900", "set notifications.popups []", "wait 500", "toggle rail.palette", "wait 1000", "toggle rail.palette", "wait 500", "set audio.sink.volume 0.4", "wait 700");
} elsif ($part eq "two") {
  my @ws = map { my $n = $_; { id => $n, name => "$n", focused => $n == 1 ? T : F, active => $n == 1 || $n == 6 ? T : F, occupied => T, urgent => F, screen => $n < 6 ? "DP-1" : "DP-2",
    windows => [ map { +{ %$_, workspace => $n, id => "$n$_->{id}", focused => $n == 1 ? $_->{focused} : F } } @wins[0 .. ($n % 4)] ] } } 1 .. 8;
  step("set workspaces.all " . js(\@ws), "set windows.all " . js([ map { @{ $_->{windows} } } @ws ]), "wait 2600", "wait 300", "set drawer.at DP-2", "set drawer.peek true", "wait 900", "set drawer.peek false", "wait 500", "toggle rail.palette", "wait 900");
} elsif ($part eq "acts") {
  # what is asked of the services: a click on the map, the palette, a card's button, a door shut by its own click
  now(1, "t1"); step("wait 2600", "wait 300", "click 28,123 on bar", "wait 300", "click 28,193 on bar", "wait 300");
  step("toggle rail.palette", "wait 500", "set finder.query guided", "wait 200"); key("Return", 500);
  step("toggle rail.palette", "wait 500", "set finder.query editor", "wait 200"); key("Return", 500);
  step("toggle rail.palette", "wait 500", "set finder.query \"workspace 3\"", "wait 200"); key("Return", 500);
  step("toggle rail.palette", "wait 500"); key("w +ctrl", 200); step("set finder.query restart", "wait 200"); key("Return", 500); key("Return", 500);
  step("set notifications.popups " . js([ note(2, "file", "Pictures", "Forty photos copied.", actions => [{ id => "open", label => "Open folder" }]) ]), "wait 700", "click 170,85 on #cards_box", "wait 200", "click 170,30 on #cards_box", "wait 300");
  step("pointer 28,582 on bar", "wait 500", "click 28,582 on bar", "wait 500", "mark kept", "click 28,582 on bar", "wait 700", "mark shut");
} else { die "rail.pl: no part $part\n" }
