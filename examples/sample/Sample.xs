#define PERL_NO_GET_CONTEXT
#include "EXTERN.h"
#include "perl.h"
#include "XSUB.h"

MODULE = CIP2::Sample    PACKAGE = CIP2::Sample

PROTOTYPES: DISABLE

int
add(a, b)
    int a
    int b
  CODE:
    RETVAL = a + b;
  OUTPUT:
    RETVAL

int
pointer_size()
  CODE:
    RETVAL = (int) sizeof(void *);
  OUTPUT:
    RETVAL
