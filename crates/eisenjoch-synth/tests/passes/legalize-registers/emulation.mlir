// RUN: opt --technology=../../technologies/fabulous --passes=legalize-registers,canonicalize %s | FileCheck %s

// CHECK-LABEL: hw.module @enable_and_reset_share_the_cell(
// CHECK: hw.instance "r" @"$flip_flop"<RESET: i1 = false>(CLK: {{%.+}}: i1, EN: %e: i1, RST: %s: i1, D: %d: i1) -> (Q: i1)
hw.module @enable_and_reset_share_the_cell(in %clk : !seq.clock, in %d : i1, in %e : i1, in %s : i1, out q : i1) {
  %false = hw.constant false
  %0 = comb.mux %s, %false, %d : i1
  %1 = comb.mux %e, %0, %r : i1
  %r = seq.firreg %1 clock %clk : i1
  hw.output %r : i1
}

// CHECK-LABEL: hw.module @reset_above_enable(
// CHECK: [[ENABLE:%.+]] = comb.or {{(bin )?}}%e, %s : i1
// CHECK: hw.instance "r" @"$flip_flop"<RESET: i1 = true>(CLK: {{%.+}}: i1, EN: [[ENABLE]]: i1, RST: %s: i1, D: %d: i1) -> (Q: i1)
hw.module @reset_above_enable(in %clk : !seq.clock, in %d : i1, in %e : i1, in %s : i1, out q : i1) {
  %true = hw.constant true
  %0 = comb.mux %e, %d, %r : i1
  %r = seq.firreg %0 clock %clk reset sync %s, %true : i1
  hw.output %r : i1
}

// CHECK-LABEL: hw.module @initial_value_one(
// CHECK: [[DATA:%.+]] = comb.xor {{(bin )?}}%d, %true : i1
// CHECK: [[CELL:%.+]] = hw.instance "r" @"$flip_flop"<RESET: i1 = true>(CLK: {{%.+}}: i1, EN: %true: i1, RST: %s: i1, D: [[DATA]]: i1) -> (Q: i1)
// CHECK: comb.xor {{(bin )?}}[[CELL]], %true
hw.module @initial_value_one(in %clk : !seq.clock, in %d : i1, in %s : i1, out q : i1) {
  %false = hw.constant false
  %r = seq.firreg %d clock %clk reset sync %s, %false preset 1 : i1
  hw.output %r : i1
}

// CHECK-LABEL: hw.module @falling_edge(
// CHECK: [[CLOCK:%.+]] = comb.xor {{(bin )?}}{{%.+}}, %true : i1
// CHECK: hw.instance "r" @"$flip_flop"<RESET: i1 = false>(CLK: [[CLOCK]]: i1, EN: %true: i1, RST: %false: i1, D: %d: i1) -> (Q: i1)
hw.module @falling_edge(in %clk : !seq.clock, in %d : i1, out q : i1) {
  %inverted = seq.clock_inv %clk
  %r = seq.firreg %d clock %inverted : i1
  hw.output %r : i1
}
