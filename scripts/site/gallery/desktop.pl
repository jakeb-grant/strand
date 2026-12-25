# desktop.pl: the clip of examples/desktop, in parts, on Kit's invented
# machine with a fuller set of apps. The parts named `t-…` are not in the
# clip: they drive every surface, for looking at (gallery.sh desktop t-…).
use strict; use warnings; use Kit;
my @clip = qw(open launch control notes style);
my $part = shift or do { print "@clip\n"; exit };

my @more = ([qw(calendar Calendar Office)], [qw(photos Photos Graphics)], [qw(notes Notes Office)], [qw(calc Calculator Utility)],
  [qw(settings Settings Settings)], [qw(video Videos Video)], [qw(draw Sketch Graphics)], [qw(chat Chat Network)], [qw(books Books Office)],
  [qw(weather Weather Utility)], [qw(maps Maps Utility)], [qw(chess Chess Game)], [qw(sheet Sheets Office)], [qw(write Writer Office)],
  [qw(archive Archives Utility)], [qw(disk Disks System)], [qw(sync Sync Network)], [qw(pass Passwords Utility)]);
$APP{$_->[0]} = { id => $_->[0], name => $_->[1], icon => "app-$_->[0]", comment => undef, categories => [$_->[2]], actions => [] } for @more;
my %cat = (web => "Network", mail => "Network", music => "Audio", edit => "Development", term => "System", file => "System");
$APP{$_}{categories} = [$cat{$_}] for keys %cat;
$APP{web}{actions} = [{ id => "new-window", name => "New window", app => "web" }, { id => "private", name => "New private window", app => "web" }];

# Each part runs on a copy of the shell, with the kit's apps in its dock.
sub begin { my ($svc, $head, %o) = @_;
  my $copy = "target/gallery/desktop-config/$part";
  system("rm -rf $ROOT/$copy && mkdir -p $ROOT/$copy && cp $ROOT/examples/desktop/*.strand $ROOT/examples/desktop/settings.toml $ROOT/$copy/") == 0 or die "desktop: no copy\n";
  # (the sandbox reads no settings file, so what the kit wants becomes the default)
  my $pins = js($o{pins} // [qw(web file mail edit music photos)]);
  system("sed", "-i", "s/apps: \\[text\\] = .*]/apps: [text] = $pins/", "$ROOT/$copy/dock.strand");
  scene("gallery-desktop-$part", "examples/desktop: $part", $copy,
    { "system.dark" => F, "session.can_suspend" => T, "session.can_reboot" => T, "session.can_power_off" => T, "power.available" => T, "power.profile" => "balanced",
      "network.kind" => "wifi", "wm.name" => "Hyprland", %{ $svc // {} } }, { wall => '"2026-05-14T10:24:00+02:00"', %{ $head // {} } });
  step("set power.profiles " . js([qw(power_saver balanced performance)]));
}
sub sinks { step("set audio.source.volume 0.7", "set audio.sinks " . js([map { { id => $_->[0], name => "s$_->[0]", description => $_->[1], volume => 0.55, muted => F, icon => $_->[2], default => $_->[3] } }
    [1, "Desk speakers", "audio-speakers", T], [2, "Wireless headphones", "audio-headphones", F], [3, "HDMI monitor", "video-display", F]]),
  "set audio.sources " . js([{ id => 4, name => "m", description => "Built-in microphone", volume => 0.7, muted => F, icon => "audio-input-microphone", default => T }]),
  "set audio.streams " . js([{ id => 9, app => "Music", icon => "app-music", direction => "output", volume => 0.8, muted => F, device => 1 }])) }
sub blue { step("set bluetooth.devices " . js([map { { address => $_->[0], name => $_->[1], icon => $_->[2], connected => $_->[3], battery => $_->[4], connecting => F, disconnecting => F } }
    ["AA:01", "Wireless headphones", "audio-headphones", T, 0.64], ["AA:02", "Travel mouse", "input-mouse", F, undef]]),
  "set bluetooth.nearby " . js([{ address => "AA:03", name => "Kitchen speaker", icon => "audio-speakers", connected => F, battery => undef, connecting => F, disconnecting => F }])) }
sub kept { step("set notifications.all " . js([@_]), "set notifications.count " . scalar(@_)) }
sub at { my ($h, $m) = @_; { year => 2026, month => 5, day => 14, weekday => 4, hour => $h, minute => $m } }
my @notes = (
  note(1, "calendar", "Lunch with Ines", "13:00 at the harbour", time => at(8, 30)),
  note(2, "sync", "Sync finished", "412 files are up to date", time => at(9, 2)),
  note(3, "mail", "Oren", "The drawings are in the shared folder. Have a look before Friday if you can.", time => at(9, 41), can_activate => T),
  note(4, "chat", "Priya", "Are we still on for the walk after work?", time => at(10, 12), can_activate => T));

# on(file, pattern, [x, y], steps): the pointer steps on the surface (a panel,
# a bar, a popup) whose line in that file matches, with places given on the
# screen: x, y is where that surface's buffer starts, shadow included, since a
# step counts from there. The other steps as they are.
sub on { my ($file, $re, $from, @l) = @_; open my $f, "<", "$ROOT/examples/desktop/$file.strand" or die $!;
  my ($n) = grep { $_->[1] =~ $re } do { my $i = 0; map { [++$i, $_] } <$f> }; die "desktop: no $re in $file" unless $n; $n->[1] =~ /^(\s*)/;
  my $at = " on \@$file.strand:$n->[0]:" . (1 + length $1);
  map { if (/^(?:click|pointer|glide|drag)/) { s/(-?[\d.]+),(-?[\d.]+)/($1 - $from->[0]) . "," . ($2 - $from->[1])/ge; $_ . $at } else { $_ } } map { "$_" } @l }
sub Control { on("control", qr{^panel Control}, [811, 38], @_) } sub Today { on("today", qr{^panel Today}, [0, 38], @_) } sub Launcher { on("launcher", qr{^panel Launcher}, [0, 0], @_) }
sub Wall { on("wallpaper", qr{^panel Wallpaper}, [0, 0], @_) }
sub Dock { on("dock", qr{^bar Dock}, [0, 619], @_) } sub Top { on("bar", qr{^bar Bar}, [0, 0], @_) }
sub focused { step("set windows.focused " . js($_[0])) }
sub tray { my ($open) = @_; my $i = 0;
  my $e = sub { my ($label, %o) = @_; { id => ++$i, item => "a", label => $label, enabled => T, kind => "standard", toggle => "", checked => F, children => [], %o } };
  step("set tray.items " . js([
    { id => "a", title => "Backups", icon => "app-disk", status => "active", menu => { item => "a", opened => $open ? T : F, items => [
      $e->("Back up now"), $e->("Last backup: today, 08:00", enabled => F), $e->("", kind => "separator"), $e->("Automatic", toggle => "checkmark", checked => T),
      $e->("How often", children => [$e->("Hourly", toggle => "radio", checked => T), $e->("Daily", toggle => "radio")]), $e->("Quit", shortcut => "Ctrl+Q")] } },
    { id => "b", title => "Chat", icon => "app-chat", status => "active", menu => { item => "b", opened => F, items => [] } }])) }
# The clip is somebody using a mouse. go(surface, x, y, ms) glides there from
# where the pointer was, slow at both ends; hit() goes and clicks. The comments
# it leaves in the scenario are for whoever draws a pointer on the frames.
my @was = (640, 420);
sub go { my ($on, $x, $y, $ms) = @_; my ($n, @from) = (6, @was); my @l;
  for my $i (1 .. $n) { my $t = $i / $n; my $e = $t * $t * (3 - 2 * $t); my @to = map { sprintf "%.1f", $was[$_] + (($x, $y)[$_] - $was[$_]) * $e } 0, 1;
    push @l, sprintf("# pointer %s,%s -> %s,%s", @from, @to), sprintf("glide %s,%s -> %s,%s over %d", @from, @to, $ms / $n); @from = @to }
  @was = ($x, $y); step($on->(@l)) }
sub hit { my ($on, $x, $y, $ms) = @_; go(@_); step("wait 60", $on->("click $x,$y")) }
# show(workspace, window): what is on screen, and which window has the focus
sub show { my ($ws, $w) = @_; $_->{focused} = $_ == $w ? T : F for @WINS;
  step("set windows.all " . js(\@WINS), "set workspaces.all " . js(spaces($ws))); focused($w) }
my %playing = ("media.playing" => T, "media.length" => 214000, "media.position" => 0.3, "media.elapsed" => 64000, "media.can_next" => T, "media.can_previous" => T);
sub start { my %o = @_; @was = @{ $o{at} } if $o{at}; begin(\%playing); sinks(); blue(); tray(0); kept(@notes[0 .. ($o{kept} // 1)]); show(@{ $o{show} // [1, $WINS[0]] }); step("wait 2700") }
sub search { my ($q, @a) = @_; step("answer apps.search " . js([map { { app => $APP{$_}, score => 1, ranges => [] } } @a]), "set launcher.query " . js($q)) }
sub walk { push @WINS, win("maps", "Harbour walk", 3, 0, 9, 9, 9, 9); [3, $WINS[-1]] }   # what the second part launches

my %clip = (
  # along the dock to a window, then to another workspace
  open => sub { start(); step("wait 300"); go(\&Dock, 724, 678, 380); go(\&Dock, 484, 678, 560); step("wait 60", Dock("click 484,678")); show(1, $WINS[2]); step("wait 420");
    hit(\&Top, 122, 19, 500); show(3, $WINS[4]); step("wait 400") },
  # the app grid, a search, and the app in the dock
  launch => sub { start(at => [122, 19], show => [3, $WINS[4]]); hit(\&Dock, 424, 678, 500); step("wait 520");
    search("m", qw(maps mail music)); step("wait 200"); search("ma", qw(maps mail)); step("wait 300"); hit(\&Launcher, 325, 180, 380); step("wait 250"); show(@{ walk() }); step("wait 700") },
  # louder, then onto another network with its password
  control => sub { start(at => [325, 180], show => walk()); hit(\&Top, 1200, 19, 460); step("wait 400"); go(\&Control, 1068, 290, 320); step("wait 60", "# pointer 1068,290 -> 1150,290", Control("drag 1068,290 -> 1150,290 over 420")); @was = (1150, 290);
    hit(\&Control, 1056, 92, 360); step("wait 420"); hit(\&Control, 1000, 190, 300); step("wait 300", "type 9 over 420", "wait 100"); hit(\&Control, 1200, 281, 320);
    step("set network.connecting \"Lantern House\"", "wait 600"); my $n = networks(); $_->{active} = $_->{known} = $_->{ssid} eq "Lantern House" ? T : F for @$n;
    step("set network.connecting null", "set network.access_points " . js($n), "set network.ssid \"Lantern House\"", "wait 600") },
  # two notifications, the clock's panel, the next month, and none left
  notes => sub { start(at => [1200, 281], kept => 1, show => walk()); my @t = @notes[2, 3]; step("set notifications.popups " . js([$t[1]])); kept(@notes[0, 1, 3]); step("wait 500", "set notifications.popups " . js([@t[1, 0]])); kept(@notes); step("wait 550");
    go(\&Top, 640, 19, 500); step("wait 60", "set notifications.popups []", Top("click 640,19"), "wait 600"); hit(\&Today, 960, 137, 400); step("wait 380"); hit(\&Today, 647, 76, 400); kept(); step("wait 600") },
  # dark, and another accent
  style => sub { start(at => [647, 76], kept => 1, show => walk()); hit(\&Top, 1200, 19, 460); step("wait 360"); hit(\&Control, 1056, 160, 340); step("wait 380"); hit(\&Control, 1192, 160, 320); step("wait 650");
    hit(\&Control, 1000, 260, 340); step("wait 650"); hit(\&Wall, 560, 300, 460); step("wait 600") },
);

my $long = "A very long document title that somebody typed in full, with a subtitle, a date and a version (final, really final) - Writer";

my %scenes = (
  't-bar' => sub { begin(); sinks(); blue(); focused($WINS[0]); tray(0);
    step("wait 2900", "mark rest", "wait 300", "mark spaces", Top("glide 90,19 -> 122,19 over 200"), "wait 700", Top("click 122,19"), "wait 200",
      "mark window", Top("click 330,19"), "wait 600", Top("click 850,19"), "wait 300", "mark tray", Top("pointer 1062,19"), "wait 200");
    tray(1); step("wait 500", on("tray", qr{popup \{ open: <-> open}, [925, 19], "click 1062,180"), "wait 600") },
  't-toggle' => sub { begin(); kept(@notes); step("wait 2900", "click 1200,19", "wait 600", "click 1200,19", "wait 600", "click 640,19", "wait 600", "click 1200,19", "wait 600",
      "click 26,19", "wait 500", Launcher("click 100,400"), "wait 500", Dock("click 424,678"), "wait 500", Launcher("click 424,690"), "wait 600") },
  't-control' => sub { begin({ "media.playing" => T, "media.length" => 214000, "media.position" => 0.3, "media.elapsed" => 64000, "media.can_next" => T, "media.can_previous" => T, "battery.time_left" => 11400000 }); sinks(); blue();
    step("wait 2900", "click 1200,19", "wait 600", "mark sound", Control("click 1240,290"), "wait 700", Control("drag 1000,236 -> 1060,236 over 300"), "wait 300", "key Escape", "wait 500", "mark bluetooth", Control("click 1244,92"), "wait 700", Control("pointer 1000,130"), "wait 300",
      "key Escape", "wait 500", "mark style", Control("click 1056,160"), "wait 600", "key Escape", "wait 500", "mark power", Control("click 1240,499"), "wait 600", Control("click 1000,270"), "wait 600", "key Escape", "wait 400") },
  't-wifi' => sub { begin(); step("wait 2900", "click 1200,19", "wait 500", Control("click 1056,92"), "wait 700", "mark password", Control("click 1000,190"), "wait 600", "type 9 over 300", "wait 200", "key Return", "set network.connecting \"Lantern House\"", "wait 500",
      "set network.connecting null", "emit network.failed \"Lantern House\" \"bad password\"", "wait 600", "type 9 over 200", "key Return", "set network.ssid \"Lantern House\"", "wait 600", "mark other", Control("click 1000,286"), "wait 600",
      "mark active", Control("click 1000,120"), "wait 600", "mark off", "set network.wifi false", "wait 500") },
  't-launcher' => sub { begin(); step("wait 2900", Dock("click 424,678"), "wait 600", "key Right", "wait 100", "key Down", "wait 400", "mark hover", Launcher("glide 500,300 -> 700,340 over 200"), "wait 500", "mark menu", Launcher("click 700,340 right"), "wait 600", Launcher("click 1000,90"), "wait 300",
      "mark group", Launcher("click 440,152"), "wait 600", "mark search", "answer apps.search " . js([map { { app => $APP{$_}, score => 1, ranges => [] } } qw(mail maps music)]), "type 1", "wait 600", "answer apps.search []", "type 4 over 200", "wait 600") },
  't-dock' => sub { begin(); step("wait 2900", "mark hover", Dock("glide 700,640 -> 664,678 over 200"), "wait 900", "mark menu", Dock("click 484,678 right"), "wait 600", "mark unpin", on("dock", qr{popup \{ open: <-> menu}, [330, 354], "click 476,574"), "wait 700", "mark running", Dock("click 855,678 right"), "wait 600", Dock("click 990,700"), "wait 300", "mark drag",
      Dock("drag 544,678 -> 730,678 over 500"), "wait 700", Dock("click 484,678 middle"), "wait 200") },
  't-toasts' => sub { begin(); my @t = (note(11, "calendar", "Lunch with Ines", "13:00 at the harbour, table by the window", time => at(10, 24), actions => [{ id => "s", label => "Snooze", notification => 11 }, { id => "o", label => "Open", notification => 11 }]),
      note(12, "sync", "Copying the photos", "318 of 412 files", time => at(10, 24), progress => 0.77), note(13, "disk", "The disk is almost full", "Only 1.2 GiB are left on the home folder's disk. Remove what you don't need, or move it to another drive before the next backup runs.", time => at(10, 24), urgency => "critical"));
    step("wait 2900", "set notifications.popups " . js([$t[0]]), "wait 700", "set notifications.popups " . js(\@t), "wait 700", on("toasts", qr{^panel Toasts}, [840, 38], "pointer 1100,100"), "wait 400", "set audio.sink.volume 0.62", "wait 400", "set audio.sink.muted true", "wait 400", "set brightness.level 0.3", "wait 600", "wait 1700") },
  't-dialogs' => sub { begin(); step("wait 2900", 'set polkit.request {"action_id":"x","message":"Authentication is needed to install software","command":"/usr/bin/packages install sketch","icon":"","user":"sam","users":["sam"],"prompt":"Password: ","echo":false,"info":""}', "wait 700", "type 8 over 300", "wait 200",
      "key Return", "set polkit.busy true", "wait 500", "set polkit.busy false", "set polkit.failed true", "wait 500", "set polkit.request null", "wait 500",
      'set bluetooth.request {"device":{"address":"AA:03","name":"Kitchen speaker","icon":"audio-speakers"},"kind":"confirm","code":"482913","entered":0,"service":""}', "wait 700", 'set bluetooth.request {"device":{"address":"AA:03","name":"Travel keyboard","icon":"input-keyboard"},"kind":"pin","code":"","entered":0,"service":""}', "wait 500", "set bluetooth.request null", "wait 400") },
  't-bare' => sub { begin({ "battery.present" => F, "network.available" => F, "network.connected" => F, "network.wifi" => F, "network.wifi_present" => F, "bluetooth.available" => F, "bluetooth.powered" => F,
      "brightness.available" => F, "power.available" => F, "session.can_suspend" => F, "system.hostname" => "workbench" });
    step((map { "set $_ null" } qw(media.title media.player media.artist network.ssid)), "set workspaces.all []", "set windows.all []", "wait 2900", "wait 300", "click 1240,19", "wait 600", "click 640,19", "wait 600") },
  't-long' => sub { begin({ "media.title" => "The Unreasonably Long Name of a Song (Live at the Harbour, 2019 Remaster)", "media.artist" => "The Lanterns with the Harbour Youth Orchestra", "network.ssid" => "FamilyNetwork-5GHz-Upstairs-Extender-02", "network.strength" => 0.4 });
    my @many = map { win((sort keys %APP)[$_ % 24], "$long $_", 1 + $_ % 5, 0, 0, 0, 9, 9) } 0 .. 39; my $w = win("write", $long, 1, 1, 0, 0, 9, 9);
    kept(note(1, "write", $long, "$long $long", time => at(9, 1)), note(2, "chat", "A" x 80, "B" x 200, time => at(9, 2)));
    step("set windows.all " . js([$w, @many])); focused($w); step("wait 2900", "wait 300", "click 1200,19", "wait 600", "click 640,19", "wait 600", "click 300,19", "wait 500", "click 700,19", "wait 200", Dock("click 600,678 right"), "wait 500") },
  # a press on the second monitor's bar while the first has the focus
  't-multi' => sub { my $out = ""; { open my $h, ">", \$out; my $was = select $h; begin(); select $was } $out =~ s{^screen = .*$}{screens = [{ name = "DP-1", width = 1280, height = 720, scale = 1.0 }, { name = "HDMI-A-1", width = 1600, height = 900, scale = 1.0, x = 1280 }]}m; print $out;
    my $b = spaces(1); push @$b, map { { %{$b->[4]}, id => $_, name => "$_", screen => "HDMI-A-1", active => $_ == 6 ? T : F } } 6 .. 7;
    step("set workspaces.all " . js($b), "wait 2900", "wait 300", "screen HDMI-A-1", "pointer 1500,19 on bar", "screen DP-1", "press", "release", "wait 700", "press", "release", "wait 600", "toggle launcher.open", "wait 700") },
  't-dark' => sub { begin({ "system.dark" => T, "media.playing" => T, "media.length" => 214000, "media.position" => 0.3, "media.elapsed" => 64000 }); sinks(); blue(); kept(@notes); focused($WINS[0]);
    step("wait 2900", "wait 300", "click 1200,19", "wait 600", "click 640,19", "wait 600", "click 26,19", "wait 600") },
);
($clip{$part} || $scenes{$part} or die "desktop: no part $part\n")->();
