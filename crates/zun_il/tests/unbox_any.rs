//! Round trip for the `unbox.any` kind operand.
//!
//! The byte values are pinned literally on purpose: they are the format.

use zun_il::{decode_all, disassemble, encode, Instruction, JitKind, NumKind, Opcode, Operand};

#[test]
fn unbox_any_encodes_its_kind() {
    let program = vec![
        Instruction::new(
            Opcode::UnboxAny,
            Operand::Imm32(i32::from(JitKind::Num(NumKind::F64).to_byte())),
        ),
        Instruction::new(Opcode::UnboxAny, Operand::Imm32(i32::from(JitKind::Object.to_byte()))),
        Instruction::new(Opcode::UnboxAny, Operand::Imm32(i32::from(JitKind::Other.to_byte()))),
        Instruction::simple(Opcode::Ret),
    ];
    let mut bytes = Vec::new();
    for i in &program {
        encode(i, &mut bytes);
    }
    assert_eq!(
        bytes,
        vec![
            0x77, 0x09, 0x00, 0x00, 0x00, // unbox.any f64
            0x77, 0x0B, 0x00, 0x00, 0x00, // unbox.any object
            0x77, 0xFF, 0x00, 0x00, 0x00, // unbox.any other
            0x63, // ret
        ],
        "unbox.any is a 5-byte instruction carrying its kind",
    );
    assert_eq!(decode_all(&bytes).unwrap(), program);
    let text = disassemble(&bytes).unwrap();
    assert!(text.contains("unbox.any 9"), "{text}");
    assert!(text.contains("unbox.any 11"), "{text}");
    assert!(text.contains("unbox.any 255"), "{text}");
}

#[test]
fn unbox_any_operand_is_an_imm32() {
    assert_eq!(Opcode::UnboxAny.operand(), zun_il::OperandKind::Imm32);
}
