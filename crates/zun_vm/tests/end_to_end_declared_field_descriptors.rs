//! The property descriptor of a declared field on a typed class instance, at
//! each integrity level, and whether `delete` and assignment agree with it.

mod common;
use common::*;

/// Run `probe` against a fresh typed instance after applying `restrict` to it.
fn probe_declared_field(restrict: &str, probe: &str) -> Vec<String> {
    run_with_std(&format!(
        r#"
        class Point {{
            x: number = 1;
        }}
        function describe(target: any): string {{
            const d: any = Object.getOwnPropertyDescriptor(target, "x");
            return "writable=" + d.writable + " enumerable=" + d.enumerable
                + " configurable=" + d.configurable;
        }}
        function assigns(point: Point): boolean {{
            try {{
                point.x = 5;
                return point.x === 5;
            }} catch (error: any) {{
                return false;
            }}
        }}
        function deletes(target: any): boolean {{
            try {{
                delete target.x;
                return true;
            }} catch (error: any) {{
                return false;
            }}
        }}
        function main(): void {{
            const point: Point = new Point();
            {restrict}
            {probe}
        }}
        "#
    ))
}

const DESCRIBE_ASSIGN_DELETE: &str = r#"
    console.log(describe(point));
    console.log("assigns=" + assigns(point));
    console.log("deletes=" + deletes(point));
"#;

#[test]
fn plain_instance_field_is_writable_and_configurable() {
    assert_eq!(
        probe_declared_field("", DESCRIBE_ASSIGN_DELETE),
        [
            "writable=true enumerable=true configurable=true",
            "assigns=true",
            "deletes=true",
        ]
    );
}

#[test]
fn frozen_instance_field_is_read_only_and_not_configurable() {
    assert_eq!(
        probe_declared_field("Object.freeze(point);", DESCRIBE_ASSIGN_DELETE),
        [
            "writable=false enumerable=true configurable=false",
            "assigns=false",
            "deletes=false",
        ]
    );
}

#[test]
fn sealed_instance_field_is_writable_and_not_configurable() {
    assert_eq!(
        probe_declared_field("Object.seal(point);", DESCRIBE_ASSIGN_DELETE),
        [
            "writable=true enumerable=true configurable=false",
            "assigns=true",
            "deletes=false",
        ]
    );
}

// `configurable` is compared with `delete` rather than pinned: the engine does
// not yet tell a non-extensible typed instance from a sealed one.
#[test]
fn non_extensible_instance_field_is_writable_and_configurable_matches_delete() {
    let out = probe_declared_field(
        "Object.preventExtensions(point);",
        r#"
        const d: any = Object.getOwnPropertyDescriptor(point, "x");
        console.log("writable=" + d.writable + " enumerable=" + d.enumerable);
        console.log("assigns=" + assigns(point));
        const configurable: boolean = d.configurable;
        console.log("agrees=" + (configurable === deletes(point)));
        "#,
    );
    assert_eq!(
        out,
        ["writable=true enumerable=true", "assigns=true", "agrees=true"]
    );
}
