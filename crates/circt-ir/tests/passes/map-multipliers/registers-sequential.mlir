// RUN: opt --technology=technologies/xc7 --passes=map-multipliers,remove-unused-state,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @inputs(
// CHECK-NOT: seq.firreg
// CHECK: hw.instance "product_0" @"$__MUL25X18"<A_REGS: i32 = 2, B_REGS: i32 = 1, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 0, OUTPUT_REGS: i32 = 0, PRE_ADDER: none = "NONE", ADDEND: none = "NONE", CASCADE_SHIFT: i32 = 0, NEGATE: none = "NONE">({{.+}}EN_A1: %e: i1, EN_A2: %f: i1,{{.+}}RST_B: %r: i1
// CHECK-NOT: seq.firreg
hw.module @inputs(in %clk : !seq.clock, in %a : i16, in %b : i16, in %e : i1, in %f : i1, in %r : i1, out y : i16) {
  %c0 = hw.constant 0 : i16
  %a1 = seq.firreg %0 clock %clk : i16
  %0 = comb.mux %e, %a, %a1 : i16
  %a2 = seq.firreg %1 clock %clk : i16
  %1 = comb.mux %f, %a1, %a2 : i16
  %b1 = seq.firreg %b clock %clk reset sync %r, %c0 : i16
  %p = comb.mul %a2, %b1 : i16
  hw.output %p : i16
}

// CHECK-LABEL: hw.module @product_and_output(
// CHECK-NOT: seq.firreg
// CHECK: hw.instance "product_0" @"$__MUL25X18"<A_REGS: i32 = 0, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 1, OUTPUT_REGS: i32 = 1, PRE_ADDER: none = "NONE", ADDEND: none = "NONE", CASCADE_SHIFT: i32 = 0, NEGATE: none = "NONE">({{.+}}EN_M: %e: i1, EN_P: %true: i1,{{.+}}RST_M: %false: i1, RST_P: %r: i1
// CHECK-NOT: seq.firreg
hw.module @product_and_output(in %clk : !seq.clock, in %a : i16, in %b : i16, in %e : i1, in %r : i1, out y : i16) {
  %c0 = hw.constant 0 : i16
  %p = comb.mul %a, %b : i16
  %p1 = seq.firreg %0 clock %clk preset 0 : i16
  %0 = comb.mux %e, %p, %p1 : i16
  %p2 = seq.firreg %p1 clock %clk reset sync %r, %c0 preset 0 : i16
  hw.output %p2 : i16
}

// CHECK-LABEL: hw.module @cascade_output(
// CHECK: hw.instance "product_0.0" @"$__MUL25X18"<A_REGS: i32 = 0, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 0, OUTPUT_REGS: i32 = 0, PRE_ADDER: none = "NONE", ADDEND: none = "NONE", CASCADE_SHIFT: i32 = 0, NEGATE: none = "NONE">
// CHECK: hw.instance "product_0.1" @"$__MUL25X18"<A_REGS: i32 = 0, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 0, OUTPUT_REGS: i32 = 1, PRE_ADDER: none = "NONE", ADDEND: none = "CASCADE", CASCADE_SHIFT: i32 = 17, NEGATE: none = "NONE">
// CHECK: [[LOW:%.+]] = comb.extract %product_0.0.Y from 0 : (i48) -> i17
// CHECK: seq.firreg [[LOW]] clock %clk : i17
hw.module @cascade_output(in %clk : !seq.clock, in %a : i24, in %b : i24, out y : i48) {
  %c0 = hw.constant 0 : i24
  %0 = comb.concat %c0, %a : i24, i24
  %1 = comb.concat %c0, %b : i24, i24
  %p = comb.mul %0, %1 : i48
  %p1 = seq.firreg %p clock %clk : i48
  hw.output %p1 : i48
}

// CHECK-LABEL: hw.module @pipeline_of_a_cascade(
// CHECK: hw.instance "product_0.0" @"$__MUL25X18"<A_REGS: i32 = 0, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 1, OUTPUT_REGS: i32 = 0, PRE_ADDER: none = "NONE", ADDEND: none = "NONE", CASCADE_SHIFT: i32 = 0, NEGATE: none = "NONE">
// CHECK: hw.instance "product_0.1" @"$__MUL25X18"<A_REGS: i32 = 0, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 1, OUTPUT_REGS: i32 = 1, PRE_ADDER: none = "NONE", ADDEND: none = "CASCADE", CASCADE_SHIFT: i32 = 17, NEGATE: none = "NONE">
// CHECK: seq.firreg {{%.+}} clock %clk : i17
// CHECK-NOT: seq.firreg
hw.module @pipeline_of_a_cascade(in %clk : !seq.clock, in %a : i24, in %b : i24, out y : i48) {
  %c0 = hw.constant 0 : i24
  %0 = comb.concat %c0, %a : i24, i24
  %1 = comb.concat %c0, %b : i24, i24
  %p = comb.mul %0, %1 : i48
  %p1 = seq.firreg %p clock %clk : i48
  %p2 = seq.firreg %p1 clock %clk : i48
  hw.output %p2 : i48
}

// CHECK-LABEL: hw.module @other_reader(
// CHECK: hw.instance "product_0" @"$__MUL25X18"<A_REGS: i32 = 0, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 0, OUTPUT_REGS: i32 = 0, PRE_ADDER: none = "NONE", ADDEND: none = "NONE", CASCADE_SHIFT: i32 = 0, NEGATE: none = "NONE">
// CHECK: [[PRODUCT:%.+]] = comb.extract %product_0.Y from 0 : (i48) -> i16
// CHECK: [[HELD:%.+]] = seq.firreg [[PRODUCT]] clock %clk : i16
// CHECK: hw.output [[HELD]], [[PRODUCT]] : i16, i16
hw.module @other_reader(in %clk : !seq.clock, in %a : i16, in %b : i16, out y : i16, out z : i16) {
  %p = comb.mul %a, %b : i16
  %p1 = seq.firreg %p clock %clk : i16
  hw.output %p1, %p : i16, i16
}

// CHECK-LABEL: hw.module @other_reader_of_an_input(
// CHECK: [[COPY:%.+]] = seq.firreg %a clock %clk : i16
// CHECK: hw.instance "product_0" @"$__MUL25X18"<A_REGS: i32 = 1, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 0, OUTPUT_REGS: i32 = 0, PRE_ADDER: none = "NONE", ADDEND: none = "NONE", CASCADE_SHIFT: i32 = 0, NEGATE: none = "NONE">
// CHECK: hw.output {{%.+}}, [[COPY]] : i16, i16
hw.module @other_reader_of_an_input(in %clk : !seq.clock, in %a : i16, in %b : i16, out y : i16, out z : i16) {
  %a1 = seq.firreg %a clock %clk : i16
  %p = comb.mul %a1, %b : i16
  hw.output %p, %a1 : i16, i16
}

// CHECK-LABEL: hw.module @start_value(
// CHECK: hw.instance "product_0" @"$__MUL25X18"<A_REGS: i32 = 0, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 0, OUTPUT_REGS: i32 = 0, PRE_ADDER: none = "NONE", ADDEND: none = "NONE", CASCADE_SHIFT: i32 = 0, NEGATE: none = "NONE">
// CHECK: seq.firreg {{%.+}} clock %clk preset 1 : i16
hw.module @start_value(in %clk : !seq.clock, in %a : i16, in %b : i16, out y : i16) {
  %p = comb.mul %a, %b : i16
  %p1 = seq.firreg %p clock %clk preset 1 : i16
  hw.output %p1 : i16
}

// CHECK-LABEL: hw.module @reset_value(
// CHECK: hw.instance "product_0" @"$__MUL25X18"<A_REGS: i32 = 0, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 0, OUTPUT_REGS: i32 = 0, PRE_ADDER: none = "NONE", ADDEND: none = "NONE", CASCADE_SHIFT: i32 = 0, NEGATE: none = "NONE">
// CHECK: seq.firreg {{%.+}} clock %clk reset sync %r, %c1_i16 : i16
hw.module @reset_value(in %clk : !seq.clock, in %a : i16, in %b : i16, in %r : i1, out y : i16) {
  %c1 = hw.constant 1 : i16
  %p = comb.mul %a, %b : i16
  %p1 = seq.firreg %p clock %clk reset sync %r, %c1 : i16
  hw.output %p1 : i16
}

// CHECK-LABEL: hw.module @asynchronous_reset(
// CHECK: hw.instance "product_0" @"$__MUL25X18"<A_REGS: i32 = 0, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 0, OUTPUT_REGS: i32 = 0, PRE_ADDER: none = "NONE", ADDEND: none = "NONE", CASCADE_SHIFT: i32 = 0, NEGATE: none = "NONE">
// CHECK: seq.firreg {{%.+}} clock %clk reset async %r, %c0_i16 : i16
hw.module @asynchronous_reset(in %clk : !seq.clock, in %a : i16, in %b : i16, in %r : i1, out y : i16) {
  %c0 = hw.constant 0 : i16
  %p = comb.mul %a, %b : i16
  %p1 = seq.firreg %p clock %clk reset async %r, %c0 : i16
  hw.output %p1 : i16
}

// CHECK-LABEL: hw.module @shared_reset(
// CHECK: seq.firreg %a clock %clk reset sync %r, %c0_i16 : i16
// CHECK: hw.instance "product_0" @"$__MUL25X18"<A_REGS: i32 = 1, B_REGS: i32 = 0, C_REGS: i32 = 0, D_REGS: i32 = 0, PRE_SUM_REGS: i32 = 0, PRODUCT_REGS: i32 = 0, OUTPUT_REGS: i32 = 0, PRE_ADDER: none = "NONE", ADDEND: none = "NONE", CASCADE_SHIFT: i32 = 0, NEGATE: none = "NONE">({{.+}}RST_A: %s: i1
hw.module @shared_reset(in %clk : !seq.clock, in %a : i16, in %b : i16, in %r : i1, in %s : i1, out y : i16) {
  %c0 = hw.constant 0 : i16
  %a1 = seq.firreg %a clock %clk reset sync %r, %c0 : i16
  %a2 = seq.firreg %a1 clock %clk reset sync %s, %c0 : i16
  %p = comb.mul %a2, %b : i16
  hw.output %p : i16
}
