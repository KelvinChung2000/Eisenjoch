// RUN: opt --technology=../../technologies/fabulous --passes=map-memories,canonicalize %s | FileCheck %s

// CHECK-LABEL: hw.module @no_cell_takes_contents(
// CHECK: seq.firmem
// CHECK-NOT: hw.instance
hw.module @no_cell_takes_contents(in %clk : !seq.clock, in %w : i5, in %r : i5, in %d : i4, in %we : i1, out q : i4) {
  %m = seq.firmem 0, 1, old, port_order {init = #seq.firmem.init<"eisenjoch_contents", true, true>, eisenjoch.contents = "01100110011001100110011001100110011001100110011001100110011001100110011001100110011001100110011001100110011001100110011001100110"} : <32 x 4>
  %0 = seq.firmem.read_port %m[%r], clock %clk : <32 x 4>
  seq.firmem.write_port %m[%w] = %d, clock %clk enable %we : <32 x 4>
  hw.output %0 : i4
}

// CHECK-LABEL: hw.module @without_contents(
// CHECK-NOT: seq.firmem
// CHECK: hw.instance
hw.module @without_contents(in %clk : !seq.clock, in %w : i5, in %r : i5, in %d : i4, in %we : i1, out q : i4) {
  %m = seq.firmem 0, 1, old, port_order : <32 x 4>
  %0 = seq.firmem.read_port %m[%r], clock %clk : <32 x 4>
  seq.firmem.write_port %m[%w] = %d, clock %clk enable %we : <32 x 4>
  hw.output %0 : i4
}

// CHECK-LABEL: hw.module @constant_lanes(
// CHECK-DAG: [[TRUE:%.+]] = hw.constant true
// CHECK-DAG: [[LANE:%.+]] = comb.extract {{%.+}} from 1
// CHECK-DAG: %q = seq.firreg [[LANE]] clock %clk : i1
// CHECK: comb.concat {{.*}}%q, [[TRUE]] : i1, i1
hw.module @constant_lanes(in %clk : !seq.clock, in %r : i2, out q : i2) {
  %m = seq.firmem 0, 1, old, port_order {init = #seq.firmem.init<"eisenjoch_contents", true, true>, eisenjoch.contents = "01x1110x"} : <4 x 2>
  %0 = seq.firmem.read_port %m[%r], clock %clk : <4 x 2>
  %q = seq.firreg %0 clock %clk : i2
  hw.output %q : i2
}
