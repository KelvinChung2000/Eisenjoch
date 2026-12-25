// RUN: opt --technology=tests/technologies/two-products --passes=map-cells,remove-unused-state,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @sum(
// CHECK: hw.instance "product_0" @"$sum_of_products"<IN_REGS: i1 = false, OUT_REGS: i1 = false, OUT_START: i48 = 0>
// CHECK-NOT: comb.mul
// CHECK-NOT: comb.add
hw.module @sum(in %a : i18, in %b : i18, in %c : i18, in %d : i18, in %e : i48, out y : i48) {
  %0 = comb.extract %a from 17 : (i18) -> i1
  %1 = comb.replicate %0 : (i1) -> i30
  %2 = comb.concat %1, %a : i30, i18
  %3 = comb.extract %b from 17 : (i18) -> i1
  %4 = comb.replicate %3 : (i1) -> i30
  %5 = comb.concat %4, %b : i30, i18
  %6 = comb.extract %c from 17 : (i18) -> i1
  %7 = comb.replicate %6 : (i1) -> i30
  %8 = comb.concat %7, %c : i30, i18
  %9 = comb.extract %d from 17 : (i18) -> i1
  %10 = comb.replicate %9 : (i1) -> i30
  %11 = comb.concat %10, %d : i30, i18
  %p = comb.mul %2, %5 : i48
  %q = comb.mul %8, %11 : i48
  %s = comb.add %p, %q, %e : i48
  hw.output %s : i48
}

// CHECK-LABEL: hw.module @registered_sum(
// CHECK: hw.instance "product_0" @"$sum_of_products"<IN_REGS: i1 = true, OUT_REGS: i1 = true, OUT_START: i48 = 0>(CLK: {{%.+}}: i1, EN: %en: i1, RST: %rst: i1
// CHECK-NOT: seq.firreg
// CHECK-NOT: comb.mul
// CHECK-NOT: comb.add
hw.module @registered_sum(in %clk : !seq.clock, in %en : i1, in %rst : i1, in %a : i9, in %b : i9, in %c : i9, in %d : i9, in %e : i24, out y : i24) {
  %z15 = hw.constant 0 : i15
  %z9 = hw.constant 0 : i9
  %z24 = hw.constant 0 : i24
  %ea = comb.mux %en, %a, %a1 : i9
  %na = comb.mux %rst, %z9, %ea : i9
  %a1 = seq.firreg %na clock %clk preset 0 : i9
  %eb = comb.mux %en, %b, %b1 : i9
  %nb = comb.mux %rst, %z9, %eb : i9
  %b1 = seq.firreg %nb clock %clk preset 0 : i9
  %ec = comb.mux %en, %c, %c1 : i9
  %nc = comb.mux %rst, %z9, %ec : i9
  %c1 = seq.firreg %nc clock %clk preset 0 : i9
  %ed = comb.mux %en, %d, %d1 : i9
  %nd = comb.mux %rst, %z9, %ed : i9
  %d1 = seq.firreg %nd clock %clk preset 0 : i9
  %ee = comb.mux %en, %e, %e1 : i24
  %ne = comb.mux %rst, %z24, %ee : i24
  %e1 = seq.firreg %ne clock %clk preset 0 : i24
  %wa = comb.concat %z15, %a1 : i15, i9
  %wb = comb.concat %z15, %b1 : i15, i9
  %wc = comb.concat %z15, %c1 : i15, i9
  %wd = comb.concat %z15, %d1 : i15, i9
  %p = comb.mul %wa, %wb : i24
  %q = comb.mul %wc, %wd : i24
  %s = comb.add %p, %q, %e1 : i24
  %es = comb.mux %en, %s, %y : i24
  %ns = comb.mux %rst, %z24, %es : i24
  %y = seq.firreg %ns clock %clk preset 0 : i24
  hw.output %y : i24
}

// CHECK-LABEL: hw.module @one_product(
// CHECK: hw.instance "product_0" @"$sum_of_products"<IN_REGS: i1 = false, OUT_REGS: i1 = false, OUT_START: i48 = 0>({{.*}}C: %c0_i18: i18, D: %c0_i18: i18, E: %c0_i48: i48)
hw.module @one_product(in %a : i9, in %b : i9, out y : i18) {
  %z = hw.constant 0 : i9
  %0 = comb.concat %z, %a : i9, i9
  %1 = comb.concat %z, %b : i9, i9
  %p = comb.mul %0, %1 : i18
  hw.output %p : i18
}

// CHECK-LABEL: hw.module @started_sum(
// CHECK: hw.instance "product_0" @"$sum_of_products"<IN_REGS: i1 = false, OUT_REGS: i1 = true, OUT_START: i48 = 5>
// CHECK-NOT: seq.firreg
hw.module @started_sum(in %clk : !seq.clock, in %a : i9, in %b : i9, out y : i18) {
  %z = hw.constant 0 : i9
  %0 = comb.concat %z, %a : i9, i9
  %1 = comb.concat %z, %b : i9, i9
  %p = comb.mul %0, %1 : i18
  %s = comb.add %p, %y : i18
  %y = seq.firreg %s clock %clk preset 5 : i18
  hw.output %y : i18
}
