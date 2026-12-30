// RUN: opt --technology=../../technologies/xc7 --passes=hw.module(hw-aggregate-to-comb,convert-comb-to-synth{additional-legal-ops=comb.add,comb.sub,comb.mul,comb.icmp}),cover-luts %s | FileCheck %s

// CHECK-LABEL: hw.module @wide(
// CHECK:      [[SUM:%.+]] = comb.add {{%.+}}, %b : i16
// CHECK-NEXT: [[LESS:%.+]] = comb.icmp ult [[SUM]], %a : i16
// CHECK-NEXT: [[BOTH:%.+]] = comb.truth_table [[LESS]], %s -> [false, false, false, true]
// CHECK-NEXT: hw.output [[SUM]], [[BOTH]] : i16, i1
hw.module @wide(in %a : i16, in %b : i16, in %s : i1, out y : i16, out z : i1) {
  %0 = comb.mux %s, %a, %b : i16
  %1 = comb.add %0, %b : i16
  %2 = comb.icmp ult %1, %a : i16
  %3 = comb.and %2, %s : i1
  hw.output %1, %3 : i16, i1
}

// CHECK-LABEL: hw.module @narrow(
// CHECK-NOT:     comb.{{add|sub|icmp}}
// CHECK-COUNT-4: comb.truth_table
// CHECK-NOT:     comb.{{add|sub|icmp|truth_table}}
hw.module @narrow(in %a : i2, in %b : i2, out y : i2, out z : i1, out e : i1) {
  %0 = comb.add %a, %b : i2
  %1 = comb.sub %a, %b : i2
  %2 = comb.icmp slt %1, %b : i2
  %3 = comb.icmp eq %a, %b : i2
  hw.output %0, %2, %3 : i2, i1, i1
}
