// RUN: opt --technology=../../technologies/xc7 --passes=legalize-registers,canonicalize %s | FileCheck %s

// CHECK-LABEL: hw.module @word(
// CHECK-DAG: hw.instance "r[0]" @"$flip_flop"<FALLING: i1 = false, ASYNC: i1 = false, RESET: i1 = false, START: i1 = false>(CLK: [[CLOCK:%.+]]: i1, EN: %true: i1, RST: %false: i1, D: {{%.+}}: i1) -> (Q: i1)
// CHECK-DAG: hw.instance "r[1]" @"$flip_flop"<FALLING: i1 = false, ASYNC: i1 = false, RESET: i1 = false, START: i1 = false>(CLK: [[CLOCK]]: i1, EN: %true: i1, RST: %false: i1, D: {{%.+}}: i1) -> (Q: i1)
// CHECK: comb.concat {{%.+}}, {{%.+}} {sv.namehint = "r"} : i1, i1
hw.module @word(in %clk : !seq.clock, in %d : i2, out q : i2) {
  %r = seq.firreg %d clock %clk : i2
  hw.output %r : i2
}

// CHECK-LABEL: hw.module @asynchronous_reset(
// CHECK: hw.instance "r" @"$flip_flop"<FALLING: i1 = true, ASYNC: i1 = true, RESET: i1 = true, START: i1 = false>(CLK: {{%.+}}: i1, EN: %e: i1, RST: %s: i1, D: %d: i1) -> (Q: i1)
hw.module @asynchronous_reset(in %clk : !seq.clock, in %d : i1, in %e : i1, in %s : i1, out q : i1) {
  %true = hw.constant true
  %inverted = seq.clock_inv %clk
  %0 = comb.mux %e, %d, %r : i1
  %r = seq.firreg %0 clock %inverted reset async %s, %true preset 0 : i1
  hw.output %r : i1
}

// CHECK-LABEL: hw.module @latch(
// CHECK: hw.instance "q" @"$latch"<INVERTED: i1 = true>(E: %e: i1, D: %d: i1) -> (Q: i1)
// CHECK-NOT: @eisenjoch_latch
hw.module.extern @eisenjoch_latch1(in %en "en" : i1, in %d "d" : i1, out "q" : i1) attributes {eisenjoch.definition = "module eisenjoch_latch1(input en, d, output reg q); always_latch if (en) q = d; endmodule"}
hw.module @latch(in %e : i1, in %d : i1, out q : i1) {
  %true = hw.constant true
  %0 = comb.xor %e, %true : i1
  %1 = hw.instance "q" @eisenjoch_latch1(en: %0: i1, d: %d: i1) -> (q: i1)
  hw.output %1 : i1
}
