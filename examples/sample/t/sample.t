use strict;
use warnings;
use Config;
use Test::More tests => 3;
use CIP2::Sample;

is(CIP2::Sample::add(2, 3), 5, 'compiled code works');
is(CIP2::Sample::pointer_size(), $Config{ptrsize}, 'compiled for this Perl');
is(CIP2::Sample::encoded_sum(2, 3), 'gu', 'the dependency was installed');
