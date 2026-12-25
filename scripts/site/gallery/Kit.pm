# The invented desktop every gallery clip is filmed on: apps, windows,
# workspaces, networks, a song. Nothing here is of a real machine. A scene
# (gallery/<shell>.pl) prints a scenario with it; scripts/site/gallery.sh
# runs them. The steps are eval's (docs/eval.md).
package Kit;
use strict; use warnings; use JSON::PP; use Cwd 'abs_path'; use File::Basename;
use Exporter 'import';
our @EXPORT = qw(js T F win spaces apps networks songs note scene step key @WINS %APP $ROOT);

our $ROOT = abs_path(dirname(__FILE__) . "/../../..");
my $j = JSON::PP->new->canonical->allow_nonref;
sub js { $j->encode($_[0]) }
sub T() { JSON::PP::true } sub F() { JSON::PP::false }

our %APP = (
  web   => { id => "web",   name => "Browser",  icon => "app-web",   comment => "Browse the web" },
  term  => { id => "term",  name => "Terminal", icon => "app-term",  comment => "A command line" },
  edit  => { id => "edit",  name => "Editor",   icon => "app-edit",  comment => "Edit code" },
  file  => { id => "file",  name => "Files",    icon => "app-files", comment => "Browse your files" },
  mail  => { id => "mail",  name => "Mail",     icon => "app-mail",  comment => "Read and write mail" },
  music => { id => "music", name => "Music",    icon => "app-music", comment => "Play your library" },
);
$_->{categories} = [], $_->{actions} = [] for values %APP;
sub apps { [ map { $APP{$_} } sort keys %APP ] }

# win(app, title, workspace, focused, x, y, w, h): a window, its place in
# logical px of the 1280x720 screen
my $n = 0;
sub win { my ($a, $title, $ws, $on, $x, $y, $w, $h) = @_;
  { id => "w" . ++$n, title => $title, app_id => $APP{$a}{id}, icon => $APP{$a}{icon}, workspace => $ws,
    focused => $on ? T : F, minimized => F, maximized => F, fullscreen => F, urgent => F, app => $APP{$a},
    rect => { x => $x, y => $y, width => $w, height => $h } } }
our @WINS = (
  win("edit", "shell.strand", 1, 1, 6, 46, 760, 668), win("term", "strand watch", 1, 0, 772, 46, 502, 330),
  win("web", "Strand: a guided tour", 1, 0, 772, 382, 502, 332),
  win("web", "Wayland protocols", 2, 0, 6, 46, 1268, 668),
  win("mail", "Inbox", 3, 0, 6, 46, 631, 668), win("file", "Pictures", 3, 0, 643, 46, 631, 668),
  win("music", "Library", 4, 0, 6, 46, 1268, 668));
# five workspaces, `on` the one on screen
sub spaces { my ($on) = @_;
  [ map { my $k = $_; my @w = grep { $_->{workspace} == $k } @WINS;
    { id => $k, name => "$k", focused => $k == $on ? T : F, active => $k == $on ? T : F, occupied => @w ? T : F,
      urgent => F, screen => "DP-1", windows => \@w } } 1 .. 5 ] }

sub networks { [ map { { ssid => $_->[0], strength => $_->[1], secure => $_->[2], active => $_->[3], known => $_->[3] } }
  ["Meadow", 0.86, T, T], ["Corner Cafe", 0.61, F, F], ["Lantern House", 0.44, T, F], ["Print Room", 0.27, T, F] ] }
sub songs { { title => "Slow Water", artist => "The Lanterns", player => "Music" } }
# note(id, app, summary, body, more...): a notification
sub note { my ($id, $a, $s, $b, %more) = @_;
  { id => $id, app => { name => $APP{$a}{name}, icon => $APP{$a}{icon} }, summary => $s, body => $b, urgency => "normal", actions => [], %more } }

# scene(id, about, config folder, {service => value}, {header => value}): the
# scenario's head and the state every clip starts from. A laptop on wifi, on
# battery, quiet.
sub scene { my ($id, $about, $dir, $svc, $head) = @_;
  my %svc = ( "battery.present" => T, "battery.percent" => 0.82, "network.available" => T, "network.connected" => T,
    "network.wifi" => T, "network.wifi_present" => T, "network.ssid" => "Meadow", "network.strength" => 0.86,
    "audio.sink.volume" => 0.55, "audio.sink.description" => "Desk speakers", "bluetooth.available" => T,
    "bluetooth.powered" => T, "brightness.available" => T, "brightness.level" => 0.7,
    "media.title" => "Slow Water", "media.artist" => "The Lanterns", "media.player" => "Music", "media.playing" => F, %{ $svc // {} } );
  my %head = ( warmup => 2600, %{ $head // {} } );
  print "id = ", js($id), "\nabout = ", js($about), "\nconfig_dir = ", js("$ROOT/$dir"), "\n",
    "screen = { width = 1280, height = 720, scale = 1.5 }\nicons = ", js("$ROOT/target/gallery/icons"), "\nfonts = \"local\"\n";
  print "$_ = ", (ref $head{$_} ? js($head{$_}) : $head{$_}), "\n" for sort keys %head;
  print "\n[services]\n";
  printf "%s = %s\n", js($_), js($svc{$_}) for sort keys %svc;
  print "\n=== steps\n";
  step("set workspaces.all " . js(spaces(1)), "set windows.all " . js(\@WINS), "set apps.all " . js(apps()),
    "set network.access_points " . js(networks()));
}
sub step { print join("\n", @_), "\n" }
# a key, and how long to look at what it did
sub key { my ($k, $ms) = @_; step("key $k", "wait " . ($ms // 300)) }
1;
