//! Round trip for the `const.null` kind operand.
//!
//! The byte values are pinned literally on purpose: they are the format, and a
//! test that recomputed them from the table it checks would prove nothing.

use zun_il::{decode_all, disassemble, encode, Instruction, NullKind, Opcode, Operand};

#[test]
fn const_null_encodes_its_kind() {
    let program = vec![
        Instruction::new(
            Opcode::ConstNull,
            Operand::Imm32(NullKind::Reference.to_imm()),
        ),
        Instruction::new(Opcode::ConstNull, Operand::Imm32(NullKind::Any.to_imm())),
        Instruction::simple(Opcode::ConstUndef),
        Instruction::simple(Opcode::Ret),
    ];
    let mut bytes = Vec::new();
    for i in &program {
        encode(i, &mut bytes);
    }
    assert_eq!(
        bytes,
        vec![
            0x13, 0x00, 0x00, 0x00, 0x00, // const.null ref
            0x13, 0x01, 0x00, 0x00, 0x00, // const.null any
            0xAD, // const.undef
            0x63, // ret
        ],
        "const.null is a 5-byte instruction carrying its kind",
    );
    assert_eq!(decode_all(&bytes).unwrap(), program);
    let text = disassemble(&bytes).unwrap();
    assert!(text.contains("const.null 0"), "{text}");
    assert!(text.contains("const.null 1"), "{text}");
    assert!(text.contains("const.undef"), "{text}");
}

#[test]
fn const_null_operand_is_a_kind() {
    assert_eq!(NullKind::from_imm(0), Some(NullKind::Reference));
    assert_eq!(NullKind::from_imm(1), Some(NullKind::Any));
    assert_eq!(NullKind::from_imm(7), None);
    assert_eq!(Opcode::ConstNull.operand(), zun_il::OperandKind::Imm32);
    assert_eq!(Opcode::ConstUndef.operand(), zun_il::OperandKind::None);
}
