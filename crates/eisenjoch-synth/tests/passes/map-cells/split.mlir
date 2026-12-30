// RUN: opt --technology=../../technologies/xc7 --passes=map-cells,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @one_cell(
// CHECK: hw.instance "product_0" @"$mul_add"<A_REGS: i2 = 0, B_REGS: i2 = 0, C_REGS: i1 = false, D_REGS: i1 = false, PRE_SUM_REGS: i1 = false, PRODUCT_REGS: i1 = false, OUTPUT_REGS: i1 = false, PRE_ADDER: i2 = 0, ADDEND: i2 = 0, CASCADE_SHIFT: i1 = false, NEGATE: i2 = 0>
// CHECK-NOT: hw.instance
hw.module @one_cell(in %a : i16, in %b : i12, out y : i28) {
  %c0_i12 = hw.constant 0 : i12
  %c0_i16 = hw.constant 0 : i16
  %0 = comb.concat %c0_i12, %a : i12, i16
  %1 = comb.concat %c0_i16, %b : i16, i12
  %p = comb.mul %0, %1 : i28
  hw.output %p : i28
}

// CHECK-LABEL: hw.module @cascade(
// CHECK: hw.instance "product_0.0" @"$mul_add"<A_REGS: i2 = 0, B_REGS: i2 = 0, C_REGS: i1 = false, D_REGS: i1 = false, PRE_SUM_REGS: i1 = false, PRODUCT_REGS: i1 = false, OUTPUT_REGS: i1 = false, PRE_ADDER: i2 = 0, ADDEND: i2 = 0, CASCADE_SHIFT: i1 = false, NEGATE: i2 = 0>
// CHECK: hw.instance "product_0.1" @"$mul_add"<A_REGS: i2 = 0, B_REGS: i2 = 0, C_REGS: i1 = false, D_REGS: i1 = false, PRE_SUM_REGS: i1 = false, PRODUCT_REGS: i1 = false, OUTPUT_REGS: i1 = false, PRE_ADDER: i2 = 0, ADDEND: i2 = -1, CASCADE_SHIFT: i1 = true, NEGATE: i2 = 0>({{.+}}CASCADE_IN: %product_0.0.CASCADE_OUT: i48
// CHECK: hw.instance "product_0.2" @"$mul_add"<A_REGS: i2 = 0, B_REGS: i2 = 0, C_REGS: i1 = false, D_REGS: i1 = false, PRE_SUM_REGS: i1 = false, PRODUCT_REGS: i1 = false, OUTPUT_REGS: i1 = false, PRE_ADDER: i2 = 0, ADDEND: i2 = -1, CASCADE_SHIFT: i1 = false, NEGATE: i2 = 0>({{.+}}CASCADE_IN: %product_0.1.CASCADE_OUT: i48
// CHECK-DAG: [[LOW:%.+]] = comb.extract %product_0.0.Y from 0 : (i48) -> i17
// CHECK-DAG: [[HIGH:%.+]] = comb.extract %product_0.2.Y from 0 : (i48) -> i15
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

// CHECK-LABEL: hw.module @no_adder_behind_three_cells(
// CHECK: hw.instance "product_0.1" {{.+}}CASCADE_IN: %product_0.0.CASCADE_OUT: i48
// CHECK: hw.instance "product_0.2" {{.+}}CASCADE_IN: %product_0.1.CASCADE_OUT: i48
// CHECK-NOT: comb.add
// CHECK: hw.output
hw.module @no_adder_behind_three_cells(in %a : i32, in %b : i32, out y : i32) {
  %p = comb.mul %a, %b : i32
  hw.output %p : i32
}
