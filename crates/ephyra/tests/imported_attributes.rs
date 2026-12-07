// Unless explicitly stated otherwise all files in this repository are licensed under the MIT License.
// This product includes software developed at Datadog (https://www.datadoghq.com/) Copyright 2026-Present Datadog, Inc.

//! The attributes work however they are imported (#125): the tests they emit
//! are the standard library's, not handed back to `ephyra::test`.
#![cfg(feature = "derive")]

mod glob {
    use ephyra::*;

    #[ephyra::test(tests = 5)]
    fn under_a_glob(x: u8) {
        let _ = x;
    }

    #[ephyra::generator]
    fn small(v: &u8) -> bool {
        *v < 10
    }

    #[ephyra::generator(small)]
    fn smalls() -> impl Gen<Value = u8> {
        gens::int(0u8..=9)
    }
}

mod named {
    use ephyra::test;

    #[test(tests = 5)]
    fn under_its_own_name(x: u8) {
        let _ = x;
    }
}
