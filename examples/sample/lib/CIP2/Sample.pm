package CIP2::Sample;

# ABSTRACT: A distribution that exists only to be tested by CIP2

use strict;
use warnings;
use Convert::Base32 ();

our $VERSION = '0.01';

require XSLoader;
XSLoader::load('CIP2::Sample', $VERSION);

# The sum of two integers, in base 32.
sub encoded_sum {
    my ($x, $y) = @_;
    return Convert::Base32::encode_base32(add($x, $y));
}

1;
