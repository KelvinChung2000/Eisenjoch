// RUN: opt --passes=map-memories-to-registers,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @two_words(
// CHECK: [[LOW:%.+]] = comb.xor {{(bin )?}}%w, %true
// CHECK: [[FIRST:%.+]] = comb.and {{(bin )?}}%we, [[LOW]]
// CHECK: %m_0 = seq.firreg [[NEXT:%.+]] clock %clk : i4
// CHECK: [[NEXT]] = comb.mux {{(bin )?}}[[FIRST]], %d, %m_0 : i4
// CHECK: [[SECOND:%.+]] = comb.and {{(bin )?}}%we, %w
// CHECK: %m_1 = seq.firreg [[NEXT:%.+]] clock %clk : i4
// CHECK: [[NEXT]] = comb.mux {{(bin )?}}[[SECOND]], %d, %m_1 : i4
// CHECK: comb.mux {{(bin )?}}%r, %m_1, %m_0 : i4
hw.module @two_words(in %clk : !seq.clock, in %w : i1, in %r : i1, in %d : i4, in %we : i1, out q : i4) {
  %m = seq.firmem 0, 1, old, port_order : <2 x 4>
  %0 = seq.firmem.read_port %m[%r], clock %clk : <2 x 4>
  seq.firmem.write_port %m[%w] = %d, clock %clk enable %we : <2 x 4>
  hw.output %0 : i4
}

// CHECK-LABEL: hw.module @last_write_wins(
// CHECK: [[HIT:%.+]] = comb.and {{(bin )?}}%we, %b
// CHECK: [[DATA:%.+]] = comb.mux {{(bin )?}}[[HIT]], %e, %d : i4
// CHECK: [[ENABLE:%.+]] = comb.or {{(bin )?}}%a, [[HIT]]
// CHECK: %m_1 = seq.firreg [[NEXT:%.+]] clock %clk : i4
// CHECK: [[NEXT]] = comb.mux {{(bin )?}}[[ENABLE]], [[DATA]], %m_1 : i4
hw.module @last_write_wins(in %clk : !seq.clock, in %a : i1, in %b : i1, in %r : i1, in %d : i4, in %e : i4, in %we : i1, out q : i4) {
  %m = seq.firmem 0, 1, old, port_order : <2 x 4>
  %0 = seq.firmem.read_port %m[%r], clock %clk : <2 x 4>
  seq.firmem.write_port %m[%a] = %d, clock %clk : <2 x 4>
  seq.firmem.write_port %m[%b] = %e, clock %clk enable %we : <2 x 4>
  hw.output %0 : i4
}

// CHECK-LABEL: hw.module @masked(
// CHECK-DAG: %m_0_0 = seq.firreg {{%.+}} clock %clk : i2
// CHECK-DAG: %m_0_2 = seq.firreg {{%.+}} clock %clk : i2
// CHECK-DAG: %m_1_0 = seq.firreg {{%.+}} clock %clk : i2
// CHECK-DAG: %m_1_2 = seq.firreg {{%.+}} clock %clk : i2
hw.module @masked(in %clk : !seq.clock, in %w : i1, in %r : i1, in %d : i4, in %mask : i2, out q : i4) {
  %m = seq.firmem 0, 1, old, port_order : <2 x 4, mask 2>
  %0 = seq.firmem.read_port %m[%r], clock %clk : <2 x 4, mask 2>
  seq.firmem.write_port %m[%w] = %d, clock %clk mask %mask : <2 x 4, mask 2>, i2
  hw.output %0 : i4
}

// CHECK-LABEL: hw.module @registered_read(
// CHECK: [[WORD:%.+]] = comb.mux {{(bin )?}}%r, %m_1, %m_0 : i4
// CHECK: [[READ:%.+]] = seq.firreg [[NEXT:%.+]] clock %clk : i4
// CHECK: [[NEXT]] = comb.mux {{(bin )?}}%re, [[WORD]], [[READ]] : i4
// CHECK: hw.output [[READ]]
hw.module @registered_read(in %clk : !seq.clock, in %w : i1, in %r : i1, in %d : i4, in %we : i1, in %re : i1, out q : i4) {
  %m = seq.firmem 1, 1, old, port_order : <2 x 4>
  %0 = seq.firmem.read_port %m[%r], clock %clk enable %re : <2 x 4>
  seq.firmem.write_port %m[%w] = %d, clock %clk enable %we : <2 x 4>
  hw.output %0 : i4
}

// CHECK-LABEL: hw.module @contents(
// CHECK-DAG: %m_0 = seq.firreg {{.+}} preset 2 : i2
// CHECK-DAG: %m_1 = seq.firreg {{%[^ ]+}} clock %clk : i2
hw.module @contents(in %clk : !seq.clock, in %w : i1, in %r : i1, in %d : i2, in %we : i1, out q : i2) {
  %m = seq.firmem 0, 1, old, port_order {init = #seq.firmem.init<"eisenjoch_contents", true, true>, eisenjoch.contents = "xx1x"} : <2 x 2>
  %0 = seq.firmem.read_port %m[%r], clock %clk : <2 x 2>
  seq.firmem.write_port %m[%w] = %d, clock %clk enable %we : <2 x 2>
  hw.output %0 : i2
}

// CHECK-LABEL: hw.module @nothing_writes(
// CHECK: [[INVERTED:%.+]] = comb.xor {{(bin )?}}{{.*}} : i1
// CHECK: hw.output [[INVERTED]] : i1
hw.module @nothing_writes(in %clk : !seq.clock, in %r : i2, out q : i1) {
  %m = seq.firmem 0, 1, old, port_order {init = #seq.firmem.init<"eisenjoch_contents", true, true>, eisenjoch.contents = "0x01"} : <4 x 1>
  %0 = seq.firmem.read_port %m[%r], clock %clk : <4 x 1>
  hw.output %0 : i1
}
