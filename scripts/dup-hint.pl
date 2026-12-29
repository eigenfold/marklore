#!/usr/bin/env perl
# Lookup for similar Rust functions in the repository.
# Usage:
#   perl scripts/dup-hint.pl [--rev REV] [--in REV] [--top N] FILE:FUNCTION
#   perl scripts/dup-hint.pl [--rev REV] [--in REV] [--top N] FILE:FIRST-LAST
#
# Method: normalized signature (without parameter names or lifetimes) scores +6;
# shared body features (calls, macros, chars, strings, numbers, enum paths)
# score 3/2/1/0 by document frequency across the searched tree (1-5, 6-30,
# 31-100, >100 functions). Always excludes test code and the query itself.
# Prints one line per hit and exits 0 whenever it could run; bad arguments
# exit 2 with a usage line.
use strict;
use warnings;
use File::Find;
use IPC::Open2;

BEGIN {
    binmode STDIN;
    binmode STDOUT;
    binmode STDERR;
}

my $USAGE = "usage: perl scripts/dup-hint.pl [--rev REV] [--in REV] [--top N] FILE:FUNCTION | FILE:FIRST-LAST\n";

sub die_usage {
    my ($msg) = @_;
    print STDERR "dup-hint: $msg\n" if defined $msg && length $msg;
    print STDERR $USAGE;
    exit 2;
}

# ---- CLI parsing ----
my ($rev, $in_rev);
my $top = 10;
my @pos;
while (@ARGV) {
    my $arg = shift @ARGV;
    if ($arg eq '--') {
        push @pos, @ARGV;
        last;
    } elsif ($arg eq '--rev') {
        die_usage("missing value for --rev") unless @ARGV;
        $rev = shift @ARGV;
    } elsif ($arg =~ /^--rev=(.+)$/s) {
        $rev = $1;
    } elsif ($arg eq '--in') {
        die_usage("missing value for --in") unless @ARGV;
        $in_rev = shift @ARGV;
    } elsif ($arg =~ /^--in=(.+)$/s) {
        $in_rev = $1;
    } elsif ($arg eq '--top') {
        die_usage("missing value for --top") unless @ARGV;
        my $v = shift @ARGV;
        die_usage("--top must be a positive integer") unless $v =~ /^[1-9][0-9]*$/;
        $top = int($v);
    } elsif ($arg =~ /^--top=(.*)$/s) {
        my $v = $1;
        die_usage("--top must be a positive integer") unless $v =~ /^[1-9][0-9]*$/;
        $top = int($v);
    } elsif ($arg eq '-h' || $arg eq '--help') {
        print STDERR $USAGE;
        exit 0;
    } elsif ($arg =~ /^-/) {
        die_usage("unknown option: $arg");
    } else {
        push @pos, $arg;
    }
}

die_usage("expected exactly one FILE:FUNCTION or FILE:FIRST-LAST argument") unless @pos == 1;
my $spec = $pos[0];
my ($q_file, $q_target) = $spec =~ /^(.*):([^:]+)$/
    or die_usage("invalid target '$spec' (expected FILE:FUNCTION or FILE:FIRST-LAST)");
die_usage("empty file path in '$spec'") unless length $q_file;

$q_file =~ tr{\\}{/};
$q_file =~ s{^\./+}{};

my ($q_kind, $q_fn, $q_first, $q_last);
if ($q_target =~ /^([1-9][0-9]*)-([1-9][0-9]*)$/) {
    ($q_first, $q_last) = (int($1), int($2));
    die_usage("line range start must be <= end in '$spec'") if $q_first > $q_last;
    $q_kind = 'range';
} elsif ($q_target =~ /^(?:r#)?[A-Za-z_][A-Za-z0-9_]*$/) {
    $q_fn = $q_target;
    $q_kind = 'fn';
} else {
    die_usage("invalid target '$q_target' (expected function name or FIRST-LAST)");
}

# ---- Keywords excluded from call features ----
my %KEYWORDS = map { $_ => 1 } qw(
    if while for match return let where in as move loop else break continue
    fn pub struct enum trait impl type mod use const static unsafe async
    extern dyn ref mut true false crate super self Self
);

# ---- Helper: git commands ----
sub git_rev_commit {
    my ($r) = @_;
    open my $fh, '-|', 'git', 'rev-parse', '--verify', "${r}^{commit}" or return undef;
    my $out = <$fh>;
    close $fh;
    return undef if $? != 0 || !defined $out;
    $out =~ s/\r?\n$//;
    return $out;
}

sub read_query_source {
    my ($file, $r) = @_;
    if (defined $r) {
        open my $fh, '-|', 'git', 'show', "$r:$file"
            or die_usage("failed to run git show for $r:$file");
        binmode $fh;
        local $/;
        my $src = <$fh>;
        close $fh;
        die_usage("cannot read '$file' at revision '$r'") if $? != 0 || !defined $src;
        return $src;
    } else {
        open my $fh, '<:raw', $file or die_usage("cannot read '$file': $!");
        local $/;
        my $src = <$fh>;
        close $fh;
        return $src;
    }
}

sub is_test_path {
    my ($p) = @_;
    return $p =~ m{(?:^|/)tests/|(?:^|/)tests\.rs$|_tests\.rs$};
}

sub load_search_files {
    my ($r) = @_;
    my @items; # array of [$path, $src]
    if (defined $r) {
        my @paths;
        open my $fh, '-|', 'git', 'ls-tree', '-r', '--name-only', $r, '--', 'crates'
            or die_usage("failed to run git ls-tree for '$r'");
        while (<$fh>) {
            s/\r?\n$//;
            next unless m{^crates/[^/]+/src/.*\.rs$};
            next if is_test_path($_);
            push @paths, $_;
        }
        close $fh;
        die_usage("invalid revision '$r'") if $? != 0;

        if (!@paths) {
            open my $fh2, '-|', 'git', 'ls-tree', '-r', '--name-only', $r
                or die_usage("failed to run git ls-tree for '$r'");
            while (<$fh2>) {
                s/\r?\n$//;
                next unless m{\.rs$};
                next if m{^(?:vendor|target|\.git)/};
                next if is_test_path($_);
                push @paths, $_;
            }
            close $fh2;
            die_usage("invalid revision '$r'") if $? != 0;
        }
        @paths = sort @paths;
        return \@items unless @paths;

        my ($in_fh, $out_fh);
        my $pid = open2($out_fh, $in_fh, 'git', 'cat-file', '--batch')
            or die_usage("failed to start git cat-file --batch");
        binmode $in_fh;
        binmode $out_fh;

        # Write requests in a child? No, pipe buffer might block if we write all first on large repos.
        # Send in chunks and read each response immediately to avoid deadlocking on pipe buffers.
        my $chunk = 64;
        for (my $i = 0; $i < @paths; $i += $chunk) {
            my $end = $i + $chunk - 1;
            $end = $#paths if $end > $#paths;
            for my $p (@paths[$i .. $end]) {
                print $in_fh "$r:$p\n";
            }
            $in_fh->flush() if $in_fh->can('flush');
            for my $p (@paths[$i .. $end]) {
                my $hdr = <$out_fh>;
                last unless defined $hdr;
                if ($hdr =~ /^(\S+) (\S+) ([0-9]+)\r?\n$/) {
                    my ($type, $size) = ($2, int($3));
                    my $buf = '';
                    my $rem = $size;
                    while ($rem > 0) {
                        my $got = read($out_fh, my $tmp, $rem);
                        last unless defined $got && $got > 0;
                        $buf .= $tmp;
                        $rem -= $got;
                    }
                    read($out_fh, my $nl, 1); # trailing LF
                    push @items, [$p, $buf] if $type eq 'blob';
                }
                # missing entries print "<obj> missing\n" with no body
            }
        }
        close $in_fh;
        close $out_fh;
        waitpid($pid, 0);
    } else {
        my @paths;
        if (-d 'crates') {
            find({
                no_chdir => 1,
                wanted => sub {
                    return unless -f $_ && /\.rs$/;
                    my $p = $_;
                    $p =~ tr{\\}{/};
                    $p =~ s{^\./+}{};
                    return unless $p =~ m{^crates/[^/]+/src/};
                    return if is_test_path($p);
                    push @paths, $p;
                },
            }, 'crates');
        } else {
            find({
                no_chdir => 1,
                preprocess => sub {
                    return grep { $_ ne '.git' && $_ ne 'target' && $_ ne 'vendor' } @_;
                },
                wanted => sub {
                    return unless -f $_ && /\.rs$/;
                    my $p = $_;
                    $p =~ tr{\\}{/};
                    $p =~ s{^\./+}{};
                    return if is_test_path($p);
                    push @paths, $p;
                },
            }, '.');
        }
        for my $p (sort @paths) {
            open my $fh, '<:raw', $p or next;
            local $/;
            my $src = <$fh>;
            close $fh;
            push @items, [$p, $src] if defined $src;
        }
    }
    return \@items;
}

# ---- Rust lexer (O(N) via \G.../gc) ----
sub lex_rust {
    my ($src) = @_;
    my @toks;
    my $len = length($src);
    my $line = 1;
    pos($src) = 0;

    while (pos($src) < $len) {
        if ($src =~ /\G([ \t\r\n]+)/gc) {
            $line += ($1 =~ tr/\n//);
            next;
        }
        if ($src =~ m{\G//[^\n]*}gc) {
            next;
        }
        if ($src =~ m{\G/\*}gc) {
            my $d = 1;
            while ($d > 0 && $src =~ m{\G(.*?)(\/\*|\*\/)}gcs) {
                $line += ($1 =~ tr/\n//);
                $d += ($2 eq '/*') ? 1 : -1;
            }
            last if $d > 0;
            next;
        }
        if ($src =~ /\G[bc]?r(#*)"/gc) {
            my $h = $1;
            my $p = pos($src);
            my $end = index($src, '"' . $h, $p);
            last if $end < 0;
            my $val = substr($src, $p, $end - $p);
            push @toks, ['STR', $val, $line];
            $line += ($val =~ tr/\n//);
            pos($src) = $end + 1 + length($h);
            next;
        }
        if ($src =~ /\G[bc]?"((?:\\.|[^"\\])*)"/gcs) {
            my $val = $1;
            push @toks, ['STR', $val, $line];
            $line += ($val =~ tr/\n//);
            next;
        }
        if ($src =~ /\Gb?'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|.)|[^'\\])'/gc) {
            push @toks, ['CHAR', $&, $line];
            next;
        }
        if ($src =~ /\G'[A-Za-z_][A-Za-z0-9_]*/gc) {
            push @toks, ['LIFE', $&, $line];
            next;
        }
        if ($src =~ /\G(?:r#)?[A-Za-z_][A-Za-z0-9_]*/gc) {
            push @toks, ['ID', $&, $line];
            next;
        }
        if ($src =~ /\G(?:0[xX][0-9a-fA-F_]+|0[oO][0-7_]+|0[bB][01_]+|[0-9][0-9_]*(?:\.(?=[0-9])[0-9_]+)?(?:[eE][+-]?[0-9_]+)?)(?:[iu](?:8|16|32|64|128|size)|f(?:32|64))?/gc) {
            push @toks, ['NUM', $&, $line];
            next;
        }
        if ($src =~ /\G(::|->|=>)/gc) {
            push @toks, ['P', $1, $line];
            next;
        }
        if ($src =~ /\G(.)/gcs) {
            push @toks, ['P', $1, $line];
        }
    }
    return \@toks;
}

sub match_delim {
    my ($toks, $open_idx, $open_c, $close_c) = @_;
    my $n = @$toks;
    my $d = 0;
    for (my $j = $open_idx; $j < $n; $j++) {
        my $t = $toks->[$j];
        if ($t->[0] eq 'P') {
            if ($t->[1] eq $open_c) {
                $d++;
            } elsif ($t->[1] eq $close_c) {
                $d--;
                return $j if $d == 0;
            }
        }
    }
    return $n - 1;
}

# ---- Kleene 3-valued cfg(test) evaluation (-1=false/test, 0=unknown, 1=true) ----
sub eval_cfg_expr {
    my ($toks, $start, $end, $pos_ref) = @_;
    while ($$pos_ref <= $end && $toks->[$$pos_ref][0] eq 'P' && $toks->[$$pos_ref][1] eq ',') {
        $$pos_ref++;
    }
    return 0 if $$pos_ref > $end || $toks->[$$pos_ref][0] ne 'ID';
    my $name = $toks->[$$pos_ref][1];
    $$pos_ref++;
    if ($$pos_ref <= $end && $toks->[$$pos_ref][0] eq 'P' && $toks->[$$pos_ref][1] eq '=') {
        $$pos_ref += 2;
        return 0;
    }
    if ($$pos_ref <= $end && $toks->[$$pos_ref][0] eq 'P' && $toks->[$$pos_ref][1] eq '(') {
        my $close = match_delim($toks, $$pos_ref, '(', ')');
        my $inner_pos = $$pos_ref + 1;
        my $inner_end = $close - 1;
        $$pos_ref = $close + 1;
        if ($name eq 'not') {
            return -eval_cfg_expr($toks, $inner_pos, $inner_end, \$inner_pos);
        } elsif ($name eq 'all' || $name eq 'any') {
            my $acc = $name eq 'all' ? 1 : -1;
            while ($inner_pos <= $inner_end) {
                if ($toks->[$inner_pos][0] eq 'P' && $toks->[$inner_pos][1] eq ',') {
                    $inner_pos++;
                    next;
                }
                my $v = eval_cfg_expr($toks, $inner_pos, $inner_end, \$inner_pos);
                if ($name eq 'all') {
                    $acc = $v if $v < $acc;
                } else {
                    $acc = $v if $v > $acc;
                }
            }
            return $acc;
        }
        return 0;
    }
    return $name eq 'test' ? -1 : 0;
}

sub attr_is_cfg_test {
    my ($toks, $inner_start, $inner_end) = @_;
    return 0 unless $inner_start + 1 <= $inner_end;
    return 0 unless $toks->[$inner_start][0] eq 'ID' && $toks->[$inner_start][1] eq 'cfg';
    return 0 unless $toks->[$inner_start + 1][0] eq 'P' && $toks->[$inner_start + 1][1] eq '(';
    my $close = match_delim($toks, $inner_start + 1, '(', ')');
    $close = $inner_end if $close > $inner_end;
    my $p = $inner_start + 2;
    return eval_cfg_expr($toks, $p, $close - 1, \$p) == -1 ? 1 : 0;
}

sub strip_test_code {
    my ($toks) = @_;
    my $n = @$toks;
    my @out;
    my $depth = 0;
    my $i = 0;

    while ($i < $n) {
        my $t = $toks->[$i];
        # Inner attribute #![...]
        if ($t->[0] eq 'P' && $t->[1] eq '#'
            && $i + 2 < $n && $toks->[$i + 1][0] eq 'P' && $toks->[$i + 1][1] eq '!'
            && $toks->[$i + 2][0] eq 'P' && $toks->[$i + 2][1] eq '[')
        {
            my $end = match_delim($toks, $i + 2, '[', ']');
            if ($depth == 0 && attr_is_cfg_test($toks, $i + 3, $end - 1)) {
                return undef; # entire file is #[cfg(test)]
            }
            push @out, @$toks[$i .. $end];
            $i = $end + 1;
            next;
        }
        # Outer attribute list #[...]
        if ($t->[0] eq 'P' && $t->[1] eq '#'
            && $i + 1 < $n && $toks->[$i + 1][0] eq 'P' && $toks->[$i + 1][1] eq '[')
        {
            my $attr_start = $i;
            my $is_test = 0;
            my $k = $i;
            while ($k + 1 < $n && $toks->[$k][0] eq 'P' && $toks->[$k][1] eq '#'
                && $toks->[$k + 1][0] eq 'P' && $toks->[$k + 1][1] eq '[')
            {
                my $end = match_delim($toks, $k + 1, '[', ']');
                $is_test = 1 if attr_is_cfg_test($toks, $k + 2, $end - 1);
                $k = $end + 1;
            }
            if ($is_test) {
                # Skip the annotated item (stops at top-level ';' or matching '}').
                my ($pd, $bd, $ad) = (0, 0, 0);
                my $j = $k;
                while ($j < $n) {
                    my $tj = $toks->[$j];
                    if ($tj->[0] eq 'P') {
                        my $v = $tj->[1];
                        if ($v eq '(') { $pd++; }
                        elsif ($v eq ')') { $pd-- if $pd > 0; }
                        elsif ($v eq '[') { $bd++; }
                        elsif ($v eq ']') { $bd-- if $bd > 0; }
                        elsif ($v eq '{' && $pd == 0 && $bd == 0) {
                            $j = match_delim($toks, $j, '{', '}') + 1;
                            last;
                        } elsif ($v eq ';' && $pd == 0 && $bd == 0) {
                            $j++;
                            last;
                        } elsif ($v eq ',' && $pd == 0 && $bd == 0) {
                            # e.g. #[cfg(test)] field: T,
                            $j++;
                            last;
                        }
                    }
                    $j++;
                }
                $i = $j;
                next;
            }
            push @out, @$toks[$attr_start .. $k - 1];
            $i = $k;
            next;
        }
        if ($t->[0] eq 'P') {
            if ($t->[1] eq '{') { $depth++; }
            elsif ($t->[1] eq '}') { $depth-- if $depth > 0; }
        }
        push @out, $t;
        $i++;
    }
    return \@out;
}

# ---- Signature normalization (no parameter names, no lifetimes, no whitespace) ----
sub clean_type_tokens {
    my ($toks) = @_;
    my @t = grep { $_->[0] ne 'LIFE' } @$toks;
    my @out;
    for my $i (0 .. $#t) {
        my $cur = $t[$i];
        my $prev = @out ? $out[-1] : undef;
        my $next = $i < $#t ? $t[$i + 1] : undef;
        # Drop stray commas left by removed lifetimes.
        if ($cur->[0] eq 'P' && $cur->[1] eq ',') {
            next if !$prev || ($prev->[0] eq 'P' && ($prev->[1] eq '<' || $prev->[1] eq ',' || $prev->[1] eq '('));
            next if !$next || ($next->[0] eq 'P' && ($next->[1] eq '>' || $next->[1] eq ',' || $next->[1] eq ')'));
        }
        # Drop empty <>
        if ($cur->[0] eq 'P' && $cur->[1] eq '>' && $prev && $prev->[0] eq 'P' && $prev->[1] eq '<') {
            pop @out;
            next;
        }
        push @out, $cur;
    }
    return join('', map { $_->[1] } @out);
}

sub normalize_sig {
    my ($toks, $p_start, $p_end, $ret_toks) = @_;
    my @params;
    my @cur;
    my ($pd, $bd, $br, $ad) = (0, 0, 0, 0);
    for (my $i = $p_start + 1; $i < $p_end; $i++) {
        my $t = $toks->[$i];
        if ($t->[0] eq 'P') {
            my $v = $t->[1];
            if ($v eq '(') { $pd++; }
            elsif ($v eq ')') { $pd-- if $pd > 0; }
            elsif ($v eq '[') { $bd++; }
            elsif ($v eq ']') { $bd-- if $bd > 0; }
            elsif ($v eq '{') { $br++; }
            elsif ($v eq '}') { $br-- if $br > 0; }
            elsif ($v eq '<') { $ad++; }
            elsif ($v eq '>') { $ad-- if $ad > 0; }
            elsif ($v eq ',' && $pd == 0 && $bd == 0 && $br == 0 && $ad == 0) {
                push @params, [@cur] if @cur;
                @cur = ();
                next;
            }
        }
        push @cur, $t;
    }
    push @params, [@cur] if @cur;

    my @norm_params;
    for my $p (@params) {
        my $j = 0;
        # Skip leading parameter attributes #[...]
        while ($j + 1 < @$p && $p->[$j][0] eq 'P' && $p->[$j][1] eq '#'
            && $p->[$j + 1][0] eq 'P' && $p->[$j + 1][1] eq '[')
        {
            my $d = 1;
            $j += 2;
            while ($j < @$p && $d > 0) {
                if ($p->[$j][0] eq 'P' && $p->[$j][1] eq '[') { $d++; }
                elsif ($p->[$j][0] eq 'P' && $p->[$j][1] eq ']') { $d--; }
                $j++;
            }
        }
        my @pt = @$p[$j .. $#$p];
        # Look for depth-0 single ':' (remember '::' is a single token).
        my $colon = -1;
        my ($lpd, $lbd, $lbr, $lad) = (0, 0, 0, 0);
        for my $k (0 .. $#pt) {
            if ($pt[$k][0] eq 'P') {
                my $v = $pt[$k][1];
                if ($v eq '(') { $lpd++; }
                elsif ($v eq ')') { $lpd-- if $lpd > 0; }
                elsif ($v eq '[') { $lbd++; }
                elsif ($v eq ']') { $lbd-- if $lbd > 0; }
                elsif ($v eq '{') { $lbr++; }
                elsif ($v eq '}') { $lbr-- if $lbr > 0; }
                elsif ($v eq '<') { $lad++; }
                elsif ($v eq '>') { $lad-- if $lad > 0; }
                elsif ($v eq ':' && $lpd == 0 && $lbd == 0 && $lbr == 0 && $lad == 0) {
                    $colon = $k;
                    last;
                }
            }
        }
        my @type_toks = $colon >= 0 ? @pt[$colon + 1 .. $#pt] : @pt;
        push @norm_params, clean_type_tokens(\@type_toks);
    }
    my $ret_str = ($ret_toks && @$ret_toks) ? clean_type_tokens($ret_toks) : '';
    return '(' . join(',', @norm_params) . ')->' . $ret_str;
}

# ---- Function extraction (supports nested fns, long signatures, strings/comments with braces) ----
sub extract_functions {
    my ($path, $toks) = @_;
    my $n = @$toks;
    my @funcs;
    my @stack; # active enclosing functions (ordered outermost -> innermost)

    for (my $i = 0; $i < $n; $i++) {
        my $t = $toks->[$i];
        next unless $t->[0] eq 'ID' && $t->[1] eq 'fn';
        if ($i > 0 && $toks->[$i - 1][0] eq 'P' && ($toks->[$i - 1][1] eq '.' || $toks->[$i - 1][1] eq '::')) {
            next;
        }
        next unless $i + 1 < $n && $toks->[$i + 1][0] eq 'ID';
        my $name = $toks->[$i + 1][1];
        my $start_line = $t->[2];
        my $j = $i + 2;

        # Optional generics <...>
        if ($j < $n && $toks->[$j][0] eq 'P' && $toks->[$j][1] eq '<') {
            $j = match_delim($toks, $j, '<', '>') + 1;
        }
        # Parameter list (...)
        next unless $j < $n && $toks->[$j][0] eq 'P' && $toks->[$j][1] eq '(';
        my $p_start = $j;
        my $p_end = match_delim($toks, $p_start, '(', ')');
        $j = $p_end + 1;

        # Optional return type and where clause up to '{' or ';'
        my @ret_toks;
        my $in_ret = 0;
        my $in_where = 0;
        my ($pd, $bd, $ad) = (0, 0, 0);
        my $body_open = -1;
        while ($j < $n) {
            my $tj = $toks->[$j];
            if ($tj->[0] eq 'P') {
                my $v = $tj->[1];
                if ($v eq '(') { $pd++; }
                elsif ($v eq ')') {
                    last if $pd == 0;
                    $pd--;
                } elsif ($v eq '[') { $bd++; }
                elsif ($v eq ']') {
                    last if $bd == 0;
                    $bd--;
                } elsif ($v eq '<') { $ad++; }
                elsif ($v eq '>') { $ad-- if $ad > 0; }
                elsif ($pd == 0 && $bd == 0 && $ad == 0) {
                    if ($v eq '->' && !$in_where) {
                        $in_ret = 1;
                        $j++;
                        next;
                    } elsif ($v eq '{') {
                        $body_open = $j;
                        last;
                    } elsif ($v eq ';') {
                        last;
                    } elsif ($v eq '}') {
                        last;
                    }
                }
            } elsif ($pd == 0 && $bd == 0 && $ad == 0 && $tj->[0] eq 'ID' && $tj->[1] eq 'where') {
                $in_ret = 0;
                $in_where = 1;
                $j++;
                next;
            }
            push @ret_toks, $tj if $in_ret;
            $j++;
        }
        next if $body_open < 0;

        my $body_close = match_delim($toks, $body_open, '{', '}');
        my $end_line = $toks->[$body_close][2];
        my $sig = normalize_sig($toks, $p_start, $p_end, \@ret_toks);

        while (@stack && $stack[-1]{body_end} < $i) {
            pop @stack;
        }
        my $fn = {
            path       => $path,
            name       => $name,
            start_line => $start_line,
            end_line   => $end_line,
            sig        => $sig,
            hdr_start  => $i,
            body_start => $body_open + 1,
            body_end   => $body_close - 1,
            excluded   => [],
        };
        if (@stack) {
            push @{$stack[-1]{excluded}}, [$i, $body_close];
        }
        push @funcs, $fn;
        push @stack, $fn;
    }
    return \@funcs;
}

# ---- Feature extraction ----
sub extract_features {
    my ($toks, $start, $end, $excluded) = @_;
    my %feats;
    my $n = @$toks;
    my $ex_idx = 0;
    my $ex_n = $excluded ? scalar(@$excluded) : 0;

    for (my $i = $start; $i <= $end && $i < $n; $i++) {
        if ($ex_idx < $ex_n) {
            while ($ex_idx < $ex_n && $i > $excluded->[$ex_idx][1]) {
                $ex_idx++;
            }
            if ($ex_idx < $ex_n && $i >= $excluded->[$ex_idx][0] && $i <= $excluded->[$ex_idx][1]) {
                $i = $excluded->[$ex_idx][1];
                $ex_idx++;
                next;
            }
        }
        my $t = $toks->[$i];
        my ($kind, $val) = ($t->[0], $t->[1]);
        if ($kind eq 'ID') {
            # Macro invocation: foo!( / foo![ / foo!{
            if ($i + 2 < $n && $toks->[$i + 1][0] eq 'P' && $toks->[$i + 1][1] eq '!'
                && $toks->[$i + 2][0] eq 'P'
                && ($toks->[$i + 2][1] eq '(' || $toks->[$i + 2][1] eq '[' || $toks->[$i + 2][1] eq '{'))
            {
                $feats{"mac:$val!"} = 1;
            } else {
                # Function/method call: foo( or foo::<...>(
                my $prev_is_fn = ($i > 0 && $toks->[$i - 1][0] eq 'ID' && $toks->[$i - 1][1] eq 'fn');
                if (!$prev_is_fn && !$KEYWORDS{$val} && $i + 1 < $n) {
                    my $next_is_call = 0;
                    if ($toks->[$i + 1][0] eq 'P' && $toks->[$i + 1][1] eq '(') {
                        $next_is_call = 1;
                    } elsif ($i + 3 < $n && $toks->[$i + 1][0] eq 'P' && $toks->[$i + 1][1] eq '::'
                        && $toks->[$i + 2][0] eq 'P' && $toks->[$i + 2][1] eq '<')
                    {
                        my $gt = match_delim($toks, $i + 2, '<', '>');
                        if ($gt + 1 < $n && $toks->[$gt + 1][0] eq 'P' && $toks->[$gt + 1][1] eq '(') {
                            $next_is_call = 1;
                        }
                    }
                    $feats{"call:$val"} = 1 if $next_is_call;
                }
                # Enum path: Foo::Bar
                if ($val =~ /^[A-Z]/ && $i + 2 < $n
                    && $toks->[$i + 1][0] eq 'P' && $toks->[$i + 1][1] eq '::'
                    && $toks->[$i + 2][0] eq 'ID' && $toks->[$i + 2][1] =~ /^[A-Z]/)
                {
                    $feats{"enum:${val}::$toks->[$i + 2][1]"} = 1;
                }
            }
        } elsif ($kind eq 'CHAR') {
            $feats{"ch:$val"} = 1;
        } elsif ($kind eq 'STR') {
            $feats{"str:$val"} = 1;
        } elsif ($kind eq 'NUM') {
            (my $nv = $val) =~ tr/_//d;
            $feats{"num:$nv"} = 1;
        }
    }
    return \%feats;
}

sub feat_weight {
    my ($df) = @_;
    return 3 if $df >= 1 && $df <= 5;
    return 2 if $df >= 6 && $df <= 30;
    return 1 if $df >= 31 && $df <= 100;
    return 0;
}

sub format_feat {
    my ($f) = @_;
    if ($f =~ /^str:(.*)$/s) {
        my $s = $1;
        $s =~ s/\\/\\\\/g;
        $s =~ s/\n/\\n/g;
        $s =~ s/\r/\\r/g;
        $s =~ s/\t/\\t/g;
        $s = substr($s, 0, 32) . '...' if length($s) > 35;
        return qq{"$s"};
    }
    $f =~ s/^(?:call|mac|ch|num|enum)://;
    $f =~ s/[\r\n\t]+/ /g;
    return $f;
}

# ---- Build query ----
my $q_src = read_query_source($q_file, $rev);
my $q_raw_toks = lex_rust($q_src);
my $q_toks = strip_test_code($q_raw_toks);
die_usage("'$q_file' is test-only (#![cfg(test)])") unless defined $q_toks;

my ($q_name, $q_sig, $q_feats, $q_start_line, $q_end_line);
if ($q_kind eq 'fn') {
    my $q_funcs = extract_functions($q_file, $q_toks);
    my ($found) = grep { $_->{name} eq $q_fn } @$q_funcs;
    die_usage("function '$q_fn' not found in '$q_file'" . (defined $rev ? " at '$rev'" : ''))
        unless $found;
    $q_name       = $found->{name};
    $q_sig        = $found->{sig};
    $q_start_line = $found->{start_line};
    $q_end_line   = $found->{end_line};
    $q_feats      = extract_features($q_toks, $found->{body_start}, $found->{body_end}, $found->{excluded});
} else {
    my ($lo, $hi) = (-1, -1);
    for my $i (0 .. $#$q_toks) {
        my $ln = $q_toks->[$i][2];
        if ($ln >= $q_first && $ln <= $q_last) {
            $lo = $i if $lo < 0;
            $hi = $i;
        }
    }
    $q_name       = "L$q_first-$q_last";
    $q_sig        = '';
    $q_start_line = $q_first;
    $q_end_line   = $q_last;
    if ($lo >= 0) {
        # If the range starts with a function definition, include its normalized signature.
        my $q_funcs = extract_functions($q_file, $q_toks);
        my ($hit_fn) = grep { $_->{start_line} >= $q_first && $_->{start_line} <= $q_last } @$q_funcs;
        if ($hit_fn && $hit_fn->{start_line} == $q_toks->[$lo][2]) {
            $q_sig = $hit_fn->{sig};
            $q_name = $hit_fn->{name};
        }
        $q_feats = extract_features($q_toks, $lo, $hi, undef);
    } else {
        $q_feats = {};
    }
}

# ---- Determine whether query and search target the same tree (for self-exclusion) ----
my $same_tree = 0;
if (!defined $rev && !defined $in_rev) {
    $same_tree = 1;
} elsif (defined $rev && defined $in_rev) {
    my $c1 = git_rev_commit($rev);
    my $c2 = git_rev_commit($in_rev);
    $same_tree = 1 if defined $c1 && defined $c2 && $c1 eq $c2;
}

# ---- Load and index search tree ----
my $files = load_search_files($in_rev);
my @cands;
my %df;

for my $item (@$files) {
    my ($path, $src) = @$item;
    my $raw_toks = lex_rust($src);
    my $toks = strip_test_code($raw_toks);
    next unless defined $toks;
    my $funcs = extract_functions($path, $toks);
    for my $fn (@$funcs) {
        my $feats = extract_features($toks, $fn->{body_start}, $fn->{body_end}, $fn->{excluded});
        $fn->{feats} = $feats;
        delete $fn->{excluded};
        for my $f (keys %$feats) {
            $df{$f}++;
        }
        push @cands, $fn;
    }
}

# ---- Score candidates ----
my @scored;
for my $c (@cands) {
    if ($same_tree && $c->{path} eq $q_file
        && $c->{start_line} <= $q_end_line && $c->{end_line} >= $q_start_line)
    {
        next;
    }
    my $score = 0;
    my @shared;
    if ($q_sig ne '' && $c->{sig} eq $q_sig) {
        $score += 6;
        push @shared, [6, 'sig'];
    }
    my $c_feats = $c->{feats};
    for my $f (keys %$q_feats) {
        next unless exists $c_feats->{$f};
        my $w = feat_weight($df{$f} // 0);
        next unless $w > 0;
        $score += $w;
        push @shared, [$w, $f];
    }
    next unless $score > 0;
    @shared = sort { $b->[0] <=> $a->[0] || $a->[1] cmp $b->[1] } @shared;
    push @scored, {
        path       => $c->{path},
        start_line => $c->{start_line},
        name       => $c->{name},
        score      => $score,
        shared     => \@shared,
    };
}

@scored = sort {
    $b->{score} <=> $a->{score}
        || $a->{path} cmp $b->{path}
        || $a->{start_line} <=> $b->{start_line}
} @scored;

my $limit = @scored < $top ? @scored : $top;
for (my $r = 0; $r < $limit; $r++) {
    my $hit = $scored[$r];
    my $shared_str = join(', ', map { format_feat($_->[1]) . '(' . $_->[0] . ')' } @{$hit->{shared}});
    printf "%2d  %s:%d  %s  score=%d  shared: %s\n",
        $r + 1, $hit->{path}, $hit->{start_line}, $hit->{name}, $hit->{score}, $shared_str;
}
exit 0;
