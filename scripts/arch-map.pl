#!/usr/bin/env perl
# Draws the crate map of ARCHITECTURE.md#Map from the Cargo manifests: the
# workspace members and the vendored crates they depend on, with an arrow for
# each normal dependency (dev-dependencies left out). The diagram sits between
# the two arch-map markers in ARCHITECTURE.md.
#   perl scripts/arch-map.pl           print the diagram
#   perl scripts/arch-map.pl --write   put it into ARCHITECTURE.md
#   perl scripts/arch-map.pl --check   exit 1 when ARCHITECTURE.md differs
use strict;
use warnings;

my $mode = shift // '';
use FindBin;
my $root = "$FindBin::Bin/..";

sub slurp {
    my ($f) = @_;
    open my $h, '<:raw', $f or die "arch-map: cannot read $f: $!\n";
    local $/;
    my $s = <$h>;
    close $h;
    $s =~ s/\r\n/\n/g;
    return $s;
}

# Sections of a manifest: [name] -> its lines.
sub sections {
    my ($text) = @_;
    my (%sec, $cur);
    $cur = '';
    for my $line (split /\n/, $text) {
        next if $line =~ /^\s*#/;
        if ($line =~ /^\s*\[\[?([^\]]+)\]\]?\s*$/) { $cur = $1; next; }
        push @{ $sec{$cur} }, $line;
    }
    return \%sec;
}

my $ws = sections(slurp("$root/Cargo.toml"));
my ($members_line) = grep { /^\s*members\s*=/ } @{ $ws->{workspace} || [] };
die "arch-map: no workspace members in Cargo.toml\n" unless $members_line;
my @member_paths = $members_line =~ /"([^"]+)"/g;

# Crates the workspace patches with a vendored copy.
my %vendored;
for my $line (@{ $ws->{'patch.crates-io'} || [] }) {
    $vendored{$1} = $2 if $line =~ /^\s*([\w-]+)\s*=\s*\{.*path\s*=\s*"([^"]+)"/;
}

my (%path_of, %deps);
for my $p (@member_paths) {
    my $m = sections(slurp("$root/$p/Cargo.toml"));
    my ($name) = map { /^\s*name\s*=\s*"([^"]+)"/ ? $1 : () } @{ $m->{package} || [] };
    die "arch-map: no package name in $p/Cargo.toml\n" unless $name;
    $path_of{$name} = $p;
    for my $sec (keys %$m) {
        next unless $sec eq 'dependencies' || $sec =~ /^target\..*\.dependencies$/;
        for my $line (@{ $m->{$sec} }) {
            next unless $line =~ /^\s*([\w-]+)(?:\.workspace)?\s*=\s*(.*)$/;
            my ($key, $rest) = ($1, $2);
            my $dep = $rest =~ /package\s*=\s*"([^"]+)"/ ? $1 : $key;
            $deps{$name}{$dep} = 1;
        }
    }
}

my %shown;    # crate -> path, for members and the vendored crates they use
$shown{$_} = $path_of{$_} for keys %path_of;
for my $from (keys %deps) {
    for my $dep (keys %{ $deps{$from} }) {
        $shown{$dep} = $vendored{$dep} if $vendored{$dep} && !$shown{$dep};
    }
}

sub id { my $s = shift; $s =~ s/-/_/g; return $s }
my @own = sort grep { $shown{$_} !~ m{^vendor/} } keys %shown;
my @vendor = sort grep { $shown{$_} =~ m{^vendor/} } keys %shown;
my @out = ('```mermaid', 'flowchart TB');
push @out, map { sprintf '    %s["%s"]', id($_), $_ } @own;
if (@vendor) {
    push @out, '    subgraph vendor["vendor/ (vendor/PATCHES.md)"]';
    push @out, map { sprintf '        %s["%s"]', id($_), $_ } @vendor;
    push @out, '    end';
}
for my $from (sort keys %deps) {
    for my $dep (sort keys %{ $deps{$from} }) {
        push @out, sprintf '    %s --> %s', id($from), id($dep) if $shown{$dep};
    }
}
push @out, '```';
my $diagram = join("\n", @out) . "\n";

my $begin = '<!-- arch-map: drawn by scripts/arch-map.pl from the Cargo manifests; change those and run it with --write -->';
my $end = '<!-- arch-map: end -->';
if ($mode eq '') { print $diagram; exit 0; }

my $doc_path = "$root/ARCHITECTURE.md";
open my $h, '<:raw', $doc_path or die "arch-map: cannot read $doc_path: $!\n";
my $raw = do { local $/; <$h> };
close $h;
my $crlf = $raw =~ /\r\n/;
(my $doc = $raw) =~ s/\r\n/\n/g;
my $re = qr/\Q$begin\E\n.*?\Q$end\E\n/s;
die "arch-map: ARCHITECTURE.md has no arch-map markers\n" unless $doc =~ $re;
(my $new = $doc) =~ s/$re/$begin\n$diagram$end\n/;

if ($mode eq '--check') {
    exit 0 if $new eq $doc;
    print STDERR "arch-map: the crate map in ARCHITECTURE.md no longer matches the Cargo manifests; run: perl scripts/arch-map.pl --write\n";
    exit 1;
}
die "arch-map: unknown option $mode\n" unless $mode eq '--write';
$new =~ s/\n/\r\n/g if $crlf;
open $h, '>:raw', $doc_path or die "arch-map: cannot write $doc_path: $!\n";
print $h $new;
close $h;
