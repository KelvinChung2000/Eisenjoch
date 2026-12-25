// RUN: opt --technology=technologies/xc7 --passes=map-multipliers,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @one_block(
// CHECK: hw.instance "product_0" @"$__MUL25X18"<A_REGS: i32 = 0, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 0, OUTPUT_REGS: i32 = 0, PRE_ADDER: none = "NONE", ADDEND: none = "NONE", CASCADE_SHIFT: i32 = 0, NEGATE: none = "NONE">
// CHECK-NOT: hw.instance
hw.module @one_block(in %a : i16, in %b : i12, out y : i28) {
  %c0_i12 = hw.constant 0 : i12
  %c0_i16 = hw.constant 0 : i16
  %0 = comb.concat %c0_i12, %a : i12, i16
  %1 = comb.concat %c0_i16, %b : i16, i12
  %p = comb.mul %0, %1 : i28
  hw.output %p : i28
}

// CHECK-LABEL: hw.module @cascade(
// CHECK: hw.instance "product_0.0" @"$__MUL25X18"<A_REGS: i32 = 0, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 0, OUTPUT_REGS: i32 = 0, PRE_ADDER: none = "NONE", ADDEND: none = "NONE", CASCADE_SHIFT: i32 = 0, NEGATE: none = "NONE">
// CHECK: hw.instance "product_0.1" @"$__MUL25X18"<A_REGS: i32 = 0, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 0, OUTPUT_REGS: i32 = 0, PRE_ADDER: none = "NONE", ADDEND: none = "CASCADE", CASCADE_SHIFT: i32 = 17, NEGATE: none = "NONE">({{.+}}CASCADE_IN: %product_0.0.CASCADE_OUT: i48
// CHECK: hw.instance "product_0.2" @"$__MUL25X18"<A_REGS: i32 = 0, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 0, OUTPUT_REGS: i32 = 0, PRE_ADDER: none = "NONE", ADDEND: none = "CASCADE", CASCADE_SHIFT: i32 = 0, NEGATE: none = "NONE">({{.+}}CASCADE_IN: %product_0.1.CASCADE_OUT: i48
// CHECK: [[LOW:%.+]] = comb.extract %product_0.0.Y from 0 : (i48) -> i17
// CHECK: [[HIGH:%.+]] = comb.extract %product_0.2.Y from 0 : (i48) -> i15
// CHECK: comb.concat [[HIGH]], [[LOW]] : i15, i17
hw.module @cascade(in %a : i24, in %b : i32, out y : i32) {
  %c0_i8 = hw.constant 0 : i8
  %0 = comb.concat %c0_i8, %a : i8, i24
  %p = comb.mul %0, %b : i32
  hw.output %p : i32
}

// CHECK-LABEL: hw.module @signed(
// CHECK: [[LOW:%.+]] = comb.extract %a from 0 : (i30) -> i17
// CHECK: [[UNSIGNED:%.+]] = comb.concat %c0_i8, [[LOW]] : i8, i17
// CHECK: hw.instance "product_0.0" {{.+}}A: [[UNSIGNED]]: i25
// CHECK: [[TOP:%.+]] = comb.extract %a from 17 : (i30) -> i13
// CHECK: [[SIGNED:%.+]] = comb.concat {{%.+}}, [[TOP]] : i12, i13
// CHECK: hw.instance "product_0.1" {{.+}}A: [[SIGNED]]: i25
hw.module @signed(in %a : i30, in %b : i10, out y : i40) {
  %0 = comb.extract %a from 29 : (i30) -> i1
  %1 = comb.replicate %0 : (i1) -> i10
  %2 = comb.concat %1, %a : i10, i30
  %3 = comb.extract %b from 9 : (i10) -> i1
  %4 = comb.replicate %3 : (i1) -> i30
  %5 = comb.concat %4, %b : i30, i10
  %p = comb.mul %2, %5 : i40
  hw.output %p : i40
}

// CHECK-LABEL: hw.module @zeros_below(
// CHECK: hw.instance "product_0" 
// CHECK-NOT: hw.instance
// CHECK: comb.concat {{%.+}}, %c0_i4 : i28, i4
hw.module @zeros_below(in %a : i16, in %b : i16, out y : i32) {
  %c0_i4 = hw.constant 0 : i4
  %c0_i12 = hw.constant 0 : i12
  %c0_i16 = hw.constant 0 : i16
  %0 = comb.concat %c0_i12, %a, %c0_i4 : i12, i16, i4
  %1 = comb.concat %c0_i16, %b : i16, i16
  %p = comb.mul %0, %1 : i32
  hw.output %p : i32
}

// CHECK-LABEL: hw.module @too_small(
// CHECK-NOT: hw.instance
// CHECK-NOT: comb.mul
hw.module @too_small(in %a : i4, in %b : i4, out y : i8) {
  %c0_i4 = hw.constant 0 : i4
  %0 = comb.concat %c0_i4, %a : i4, i4
  %1 = comb.concat %c0_i4, %b : i4, i4
  %p = comb.mul %0, %1 : i8
  hw.output %p : i8
}
