# pointer.pl SCENARIO TRACE SCALE: where the pointer is on every tick
# of a scenario's clip, from its `# pointer A -> B` comments, as ffmpeg
# sendcmd lines that move an overlay named p; nothing for a scenario
# with none. With CHECK=1, how far that is from what the trace recorded.
use strict; use warnings; use JSON::PP;
my ($scn, $trace, $scale) = @ARGV; local $/; open my $h, "<", $trace or die "$trace: $!\n"; my $t = decode_json(<$h>); my @f = @{ $t->{frames} };
my $k0 = $f[0]{k}; my $end = $f[-1]{k} + 60; my $ticks = sub { my $n = $_[0] * 1e6 / 16666666; my $c = int $n; $c++ if $c < $n; $c < 1 ? 1 : $c };
open $h, "<", $scn or die; my ($steps) = <$h> =~ /=== steps\n(.*)/s; my ($k, @p, @path, $first) = (0);
for (split /\n/, $steps) {
  if (/^# pointer ([\d.-]+),([\d.-]+) -> ([\d.-]+),([\d.-]+)/) { @path = ($1, $2, $3, $4); $first //= [$1, $2]; next }
  if (/^(?:glide|drag) .* over (\d+)/) { my $n = $ticks->($1); if (@path) { for my $i (0 .. $n - 1) { my $u = $n == 1 ? 1 : $i / ($n - 1); $p[$k + $i] = [ map { $path[$_] + ($path[$_+2] - $path[$_]) * $u } 0, 1 ] } @path = () } $k += $n }
  elsif (/^wait (\d+)/ or /^type \d+ over (\d+)/) { $k += $ticks->($1) } }
exit unless $first; my $c = $first; for my $i (0 .. $end) { $c = $p[$i] if $p[$i]; $p[$i] = $c }
if ($ENV{CHECK}) { my (%o, $max); $max = 0; for my $f (@f) { %o = (%o, %{ $f->{origins} // {} }); my $q = $f->{ptr} or next; my $o = $o{ $q->{s} } or next;
    my $d = abs($q->{at}[0] + $o->[0] - $p[$f->{k}][0]) + abs($q->{at}[1] + $o->[1] - $p[$f->{k}][1]); $max = $d if $d > $max } printf "%s: ends at tick %d, trace at %d, off by at most %.1f\n", $scn, $k, $f[-1]{k}, $max; exit }
my @w = (1, 3, 5, 6, 5, 3, 1);
for my $i (0 .. $end - $k0) { my ($X, $Y, $W) = (0, 0, 0); for my $d (-3 .. 3) { my $j = $k0 + $i + $d; $j = 0 if $j < 0; $j = $end if $j > $end; $X += $w[$d+3] * $p[$j][0]; $Y += $w[$d+3] * $p[$j][1]; $W += $w[$d+3] }
  printf "%.4f overlay\@p x %.2f, overlay\@p y %.2f;\n", $i / 60, $X / $W * $scale - 6, $Y / $W * $scale - 4 }
