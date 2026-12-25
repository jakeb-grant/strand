# The README clip's scenario (scripts/site/readme-clip.sh), on stdout:
# head.scn, the guide's own files word for word out of the site's
# scenarios, and steps.scn. Run from the repository's root.
use strict;
use utf8;
use open qw(:std :utf8);

my $here = 'scripts/site/readme-clip';

sub slurp {
    my ($file) = @_;
    open my $f, '<', $file or die "$file: $!\n";
    local $/;
    return <$f>;
}

# One file of a scenario, with its `=== name` line.
sub part {
    my ($scn, $file) = @_;
    slurp("eval/scenarios/docs/$scn.scn") =~ /^=== \Q$file\E\n(.*?)(?=^=== )/ms
        or die "$scn has no $file\n";
    return "=== $file\n$1";
}

# One service value a scenario sets.
sub value {
    my ($scn, $key) = @_;
    slurp("eval/scenarios/docs/$scn.scn") =~ /^("\Q$key\E".*\n)/m
        or die "$scn sets no $key\n";
    return $1;
}

my $toasts = part('toasts', 'toasts.strand');
$toasts =~ s/^  height: 180 .*\n//m or die "toasts.strand has no fixed height to drop\n";

print slurp("$here/head.scn");
print value('guide-3', $_) for qw(
    windows.focused workspaces.all tray.items battery.present battery.percent
    battery.time_left battery.icon audio.sink.volume audio.sink.muted audio.sink.icon
);
print value('guide-5-dock', 'apps.all');
print value('guide-5-control', $_) for qw(
    host.name temps.cpu ppd.profile brightness.available brightness.level bluetooth.powered
);
print qq("notifications.popups" = '[]'\n\n[seed]\n), value('guide-5-dock', 'dock.pins'), "\n";
print part('guide-5-control', $_) for qw(theme.strand services.strand);
print part('guide-3', $_) for qw(bar.strand dot.strand clock.strand volume.strand battery.strand);
print part('guide-4-launcher', 'launcher.strand'), $toasts;
print part('guide-5-control', 'control.strand'), part('guide-5-dock', 'dock.strand');
print "=== steps\n", slurp("$here/steps.scn");
