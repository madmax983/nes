use vstd::prelude::*;

verus! {

proof fn must_fail(x: u8)
    ensures x < 10,
{
}

} // verus!

fn main() {}
