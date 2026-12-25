// RUN: opt --technology=technologies/xc7 --passes=map-multipliers,remove-unused-state,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @add(
// CHECK: [[ADDEND:%.+]] = comb.concat %c0_i32, %c : i32, i16
// CHECK: hw.instance "product_0" @"$__MUL25X18"<A_REGS: i32 = 0, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 0, OUTPUT_REGS: i32 = 0, PRE_ADDER: none = "NONE", ADDEND: none = "C", CASCADE_SHIFT: i32 = 0, NEGATE: none = "NONE">({{.+}}C: [[ADDEND]]: i48
// CHECK-NOT: comb.add
hw.module @add(in %a : i16, in %b : i16, in %c : i16, out y : i16) {
  %p = comb.mul %a, %b : i16
  %s = comb.add %p, %c : i16
  hw.output %s : i16
}

// CHECK-LABEL: hw.module @subtract(
// CHECK: hw.instance "product_0" @"$__MUL25X18"<A_REGS: i32 = 0, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 0, OUTPUT_REGS: i32 = 0, PRE_ADDER: none = "NONE", ADDEND: none = "C", CASCADE_SHIFT: i32 = 0, NEGATE: none = "PRODUCT">
// CHECK: hw.instance "product_1" @"$__MUL25X18"<A_REGS: i32 = 0, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 0, OUTPUT_REGS: i32 = 0, PRE_ADDER: none = "NONE", ADDEND: none = "C", CASCADE_SHIFT: i32 = 0, NEGATE: none = "ADDEND">
// CHECK-NOT: comb.sub
hw.module @subtract(in %a : i16, in %b : i16, in %c : i16, out y : i16, out z : i16) {
  %p = comb.mul %a, %b : i16
  %s = comb.sub %c, %p : i16
  %q = comb.mul %a, %c : i16
  %t = comb.sub %q, %b : i16
  hw.output %s, %t : i16, i16
}

// CHECK-LABEL: hw.module @shifted(
// CHECK: [[HIGH:%.+]] = comb.extract %c from 4 : (i16) -> i12
// CHECK: [[ADDEND:%.+]] = comb.concat %c0_i36, [[HIGH]] : i36, i12
// CHECK: hw.instance "product_0" @"$__MUL25X18"<A_REGS: i32 = 0, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 0, OUTPUT_REGS: i32 = 0, PRE_ADDER: none = "NONE", ADDEND: none = "C", CASCADE_SHIFT: i32 = 0, NEGATE: none = "NONE">({{.+}}C: [[ADDEND]]: i48
// CHECK: [[LOW:%.+]] = comb.extract %c from 0 : (i16) -> i4
// CHECK: comb.concat {{%.+}}, [[LOW]] : i12, i4
hw.module @shifted(in %a : i12, in %b : i12, in %c : i16, out y : i16) {
  %c0_i4 = hw.constant 0 : i4
  %p = comb.mul %a, %b : i12
  %0 = comb.concat %p, %c0_i4 : i12, i4
  %s = comb.add %0, %c : i16
  hw.output %s : i16
}

// CHECK-LABEL: hw.module @truncated(
// CHECK: hw.instance "product_0" @"$__MUL25X18"<A_REGS: i32 = 0, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 0, OUTPUT_REGS: i32 = 0, PRE_ADDER: none = "NONE", ADDEND: none = "NONE", CASCADE_SHIFT: i32 = 0, NEGATE: none = "NONE">
// CHECK: comb.add {{(bin )?}}{{%.+}}, %c : i16
hw.module @truncated(in %a : i12, in %b : i12, in %c : i16, out y : i16) {
  %c0_i4 = hw.constant 0 : i4
  %p = comb.mul %a, %b : i12
  %0 = comb.concat %c0_i4, %p : i4, i12
  %s = comb.add %0, %c : i16
  hw.output %s : i16
}

// CHECK-LABEL: hw.module @accumulate(
// CHECK: hw.instance "product_0" @"$__MUL25X18"<A_REGS: i32 = 0, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 0, OUTPUT_REGS: i32 = 1, PRE_ADDER: none = "NONE", ADDEND: none = "OUTPUT", CASCADE_SHIFT: i32 = 0, NEGATE: none = "NONE">({{.+}}EN_P: %e: i1,{{.+}}RST_P: %r: i1
// CHECK-NOT: seq.firreg
hw.module @accumulate(in %clk : !seq.clock, in %a : i16, in %b : i16, in %e : i1, in %r : i1, out y : i16) {
  %c0 = hw.constant 0 : i16
  %p = comb.mul %a, %b : i16
  %s = comb.add %q, %p : i16
  %0 = comb.mux %e, %s, %q : i16
  %q = seq.firreg %0 clock %clk reset sync %r, %c0 : i16
  hw.output %q : i16
}

// CHECK-LABEL: hw.module @pre_add(
// CHECK-NOT: comb.add
// CHECK: hw.instance "product_0" @"$__MUL25X18"<A_REGS: i32 = 0, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 1, PRODUCT_REGS: i32 = 0, OUTPUT_REGS: i32 = 0, PRE_ADDER: none = "ADD", ADDEND: none = "NONE", CASCADE_SHIFT: i32 = 0, NEGATE: none = "NONE">
// CHECK: hw.instance "product_1" @"$__MUL25X18"<A_REGS: i32 = 0, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 0, OUTPUT_REGS: i32 = 0, PRE_ADDER: none = "SUBTRACT", ADDEND: none = "NONE", CASCADE_SHIFT: i32 = 0, NEGATE: none = "NONE">
// CHECK-NOT: comb.sub
hw.module @pre_add(in %clk : !seq.clock, in %a : i8, in %b : i12, in %d : i8, out y : i12, out z : i12) {
  %c0 = hw.constant 0 : i4
  %0 = comb.concat %c0, %a : i4, i8
  %1 = comb.concat %c0, %d : i4, i8
  %s = comb.add %0, %1 : i12
  %s1 = seq.firreg %s clock %clk : i12
  %p = comb.mul %b, %s1 : i12
  %t = comb.sub %0, %1 : i12
  %q = comb.mul %t, %b : i12
  hw.output %p, %q : i12, i12
}

// CHECK-LABEL: hw.module @two_products(
// CHECK: hw.instance "product_0" @"$__MUL25X18"<A_REGS: i32 = 0, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 0, OUTPUT_REGS: i32 = 0, PRE_ADDER: none = "NONE", ADDEND: none = "C", CASCADE_SHIFT: i32 = 0, NEGATE: none = "NONE">
// CHECK: hw.instance "product_1" @"$__MUL25X18"<A_REGS: i32 = 0, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 0, OUTPUT_REGS: i32 = 0, PRE_ADDER: none = "NONE", ADDEND: none = "CASCADE", CASCADE_SHIFT: i32 = 0, NEGATE: none = "NONE">({{.+}}CASCADE_IN: %product_0.CASCADE_OUT: i48
// CHECK-NOT: comb.add
hw.module @two_products(in %a : i16, in %b : i16, in %c : i16, in %d : i16, in %e : i16, out y : i16) {
  %p = comb.mul %a, %b : i16
  %q = comb.mul %c, %d : i16
  %s = comb.add %p, %q, %e : i16
  hw.output %s : i16
}

// CHECK-LABEL: hw.module @sum_with_another_reader(
// CHECK: hw.instance "product_0" @"$__MUL25X18"<A_REGS: i32 = 0, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 0, OUTPUT_REGS: i32 = 0, PRE_ADDER: none = "NONE", ADDEND: none = "NONE", CASCADE_SHIFT: i32 = 0, NEGATE: none = "NONE">
// CHECK: comb.add {{(bin )?}}{{%.+}}, %c : i16
hw.module @sum_with_another_reader(in %a : i16, in %b : i16, in %c : i16, out y : i16, out z : i16) {
  %p = comb.mul %a, %b : i16
  %s = comb.add %p, %c : i16
  hw.output %s, %p : i16, i16
}

// CHECK-LABEL: hw.module @addend_on_the_slowest_path(
// CHECK: hw.instance "product_0.0" @"$__MUL25X18"<A_REGS: i32 = 0, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 0, OUTPUT_REGS: i32 = 0, PRE_ADDER: none = "NONE", ADDEND: none = "NONE", CASCADE_SHIFT: i32 = 0, NEGATE: none = "NONE">
// CHECK: [[LATE:%.+]] = comb.divu %c, %d : i32
// CHECK: comb.add {{(bin )?}}{{%.+}}, [[LATE]] : i32
hw.module @addend_on_the_slowest_path(in %a : i32, in %b : i32, in %c : i32, in %d : i32, in %e : i32, in %f : i32, out y : i32) {
  %p = comb.mul %a, %b : i32
  %0 = comb.divu %c, %d : i32
  %s = comb.add %p, %0 : i32
  hw.output %s : i32
}
