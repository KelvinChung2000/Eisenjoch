// RUN: opt --technology=tests/technologies/plain-flip-flop --passes=legalize-registers,canonicalize %s | FileCheck %s

// CHECK-LABEL: hw.module @enable(
// CHECK: [[NEXT:%.+]] = comb.mux {{(bin )?}}%e, %d, [[STATE:%.+]] : i1
// CHECK: [[STATE]] = hw.instance "r" @"$flip_flop"(CLK: {{%.+}}: i1, D: [[NEXT]]: i1) -> (Q: i1)
hw.module @enable(in %clk : !seq.clock, in %d : i1, in %e : i1, out q : i1) {
  %0 = comb.mux %e, %d, %r : i1
  %r = seq.firreg %0 clock %clk : i1
  hw.output %r : i1
}

// CHECK-LABEL: hw.module @reset(
// CHECK: [[NEXT:%.+]] = comb.or {{(bin )?}}%d, %s : i1
// CHECK: hw.instance "r" @"$flip_flop"(CLK: {{%.+}}: i1, D: [[NEXT]]: i1) -> (Q: i1)
hw.module @reset(in %clk : !seq.clock, in %d : i1, in %s : i1, out q : i1) {
  %true = hw.constant true
  %r = seq.firreg %d clock %clk reset sync %s, %true : i1
  hw.output %r : i1
}

// CHECK-LABEL: hw.module @start_and_falling_edge(
// CHECK: [[NEXT:%.+]] = comb.xor {{(bin )?}}%d, %true : i1
// CHECK: [[CLOCK:%.+]] = comb.xor {{(bin )?}}{{%.+}}, %true : i1
// CHECK: [[STATE:%.+]] = hw.instance "r" @"$flip_flop"(CLK: [[CLOCK]]: i1, D: [[NEXT]]: i1) -> (Q: i1)
// CHECK: comb.xor {{(bin )?}}[[STATE]], %true
hw.module @start_and_falling_edge(in %clk : !seq.clock, in %d : i1, out q : i1) {
  %inverted = seq.clock_inv %clk
  %r = seq.firreg %d clock %inverted preset 1 : i1
  hw.output %r : i1
}
