#!/usr/bin/env perl
# Lets a build restored into target/ by GitHub Actions count as up to date for the files it was built from.
# A fresh checkout gives every file the current time, so Cargo would rebuild every crate of the workspace
# and vendor/ although the restored target/ holds them.
#
# Usage: perl scripts/ci-file-times.pl record | align
#   record: after a build that passed, write the hash of every tracked file and the compiler version
#           to target/ci-inputs.
#   align:  after target/ is restored, give every file whose bytes match the record, and every folder
#           with no added, removed or changed file below it, a fixed old time; every other file gets
#           the current time. Cargo then rebuilds exactly the crates whose files changed.
#           Nothing is aligned when the recipe of the build differs from the record's (a Cargo.toml,
#           Cargo.lock, .cargo/config.toml, ci.yml, check.sh, this file or the compiler): a unit that
#           only another recipe builds could then be left in target/ from older sources.
# The record is removed before the build, so a run that fails never leaves one behind.
use strict;
use warnings;
use Digest::SHA;
use File::Basename qw(dirname);

chdir dirname(__FILE__) . '/..' or die "cannot enter the repository: $!";
my $record = 'target/ci-inputs';
my $old_time = 1577836800;    # 2020-01-01 00:00 UTC

sub rustc_version {
    my $v = `rustc -V`;
    die "rustc -V failed\n" if $?;
    chomp $v;
    return $v;
}

sub tracked_hashes {
    local $/ = "\0";
    open my $ls, '-|', 'git', 'ls-files', '-z' or die "git ls-files: $!";
    my %hash;
    while (my $path = <$ls>) {
        chomp $path;
        next unless -f $path;
        $hash{$path} = Digest::SHA->new(256)->addfile($path, 'b')->hexdigest;
    }
    close $ls or die "git ls-files failed\n";
    return \%hash;
}

sub in_recipe {
    my ($path) = @_;
    return $path =~ m{(?:^|/)Cargo\.(?:toml|lock)$}
        || $path =~ m{^(?:\.cargo/config\.toml|\.github/workflows/ci\.yml|scripts/check\.sh|scripts/ci-file-times\.pl)$};
}

sub folders_of {
    my ($path) = @_;
    my @folders;
    while ($path =~ s{/[^/]*$}{}) { push @folders, $path }
    return @folders;
}

my $mode = $ARGV[0] // '';
if ($mode eq 'record') {
    my $now = tracked_hashes();
    open my $out, '>:raw', $record or die "cannot write $record: $!";
    print $out 'rustc ', rustc_version(), "\0";
    print $out "$now->{$_} $_\0" for sort keys %$now;
    close $out or die "cannot write $record: $!";
    printf "recorded %d files\n", scalar keys %$now;
    exit 0;
}
die "usage: perl scripts/ci-file-times.pl record | align\n" unless $mode eq 'align';

unless (-f $record) {
    print "no record in the restored build: nothing aligned\n";
    exit 0;
}
my %old;
my $old_rustc = '';
{
    local $/ = "\0";
    open my $in, '<:raw', $record or die "cannot read $record: $!";
    while (my $line = <$in>) {
        chomp $line;
        if ($line =~ /^rustc (.*)$/s) { $old_rustc = $1; next }
        my ($hash, $path) = $line =~ /^([0-9a-f]{64}) (.+)$/s or die "bad line in $record\n";
        $old{$path} = $hash;
    }
}
unlink $record or die "cannot remove $record: $!";

if ($old_rustc ne rustc_version()) {
    print "the restored build used another compiler ($old_rustc): nothing aligned\n";
    exit 0;
}
my $now = tracked_hashes();
for my $path (sort grep { in_recipe($_) } keys %old, keys %$now) {
    next if ($old{$path} // '') eq ($now->{$path} // '');
    print "the build recipe changed ($path): nothing aligned\n";
    exit 0;
}

my (%dirty, %folders, @changed);
my $same = 0;
for my $path (sort keys %$now) {
    $folders{$_} = 1 for folders_of($path);
    if (($old{$path} // '') eq $now->{$path}) {
        utime $old_time, $old_time, $path or die "cannot set the time of $path: $!";
        $same++;
    } else {
        utime undef, undef, $path or die "cannot set the time of $path: $!";
        $dirty{$_} = 1 for folders_of($path);
        push @changed, $path;
    }
}
for my $path (grep { !exists $now->{$_} } keys %old) {
    $dirty{$_} = 1 for folders_of($path);
    push @changed, "$path (removed)";
}
my $kept_folders = 0;
for my $folder (grep { !$dirty{$_} } keys %folders) {
    utime $old_time, $old_time, $folder or die "cannot set the time of $folder: $!";
    $kept_folders++;
}
printf "aligned %d files and %d folders; %d changed since the restored build\n", $same, $kept_folders, scalar @changed;
print "  $_\n" for @changed[0 .. ($#changed < 19 ? $#changed : 19)];
print "  ...\n" if @changed > 20;
