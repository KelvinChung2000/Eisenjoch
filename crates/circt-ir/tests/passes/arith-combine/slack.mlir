// RUN: opt --passes=arith-combine %s | FileCheck %s

// CHECK-LABEL: hw.module @late_select_without_slack(
// CHECK-NEXT: [[KEEP:%.+]] = comb.icmp ult %a, %c : i8
// CHECK-NEXT: [[DIFFERENCE:%.+]] = comb.sub %a, %b : i8
// CHECK-NEXT: [[MUX:%.+]] = comb.mux [[KEEP]], %a, [[DIFFERENCE]] : i8
// CHECK-NEXT: hw.output [[MUX]]
hw.module @late_select_without_slack(in %a : i8, in %b : i8, in %c : i8, out y : i8) {
  %0 = comb.icmp ult %a, %c : i8
  %1 = comb.sub %a, %b : i8
  %2 = comb.mux %0, %a, %1 : i8
  hw.output %2 : i8
}

// CHECK-LABEL: hw.module @late_select_with_slack(
// CHECK:      [[SUBTRACT:%.+]] = comb.xor
// CHECK-NEXT: [[MASK:%.+]] = comb.replicate [[SUBTRACT]] : (i1) -> i8
// CHECK-NEXT: [[B:%.+]] = comb.and %b, [[MASK]] : i8
// CHECK-NEXT: [[DIFFERENCE:%.+]] = comb.sub %a, [[B]] : i8
// CHECK-NEXT: hw.output [[DIFFERENCE]]
hw.module @late_select_with_slack(in %a : i8, in %b : i8, in %c : i8, out y : i8, out slow : i8) {
  %slow = comb.mul %a, %b : i8
  %0 = comb.icmp ult %a, %c : i8
  %1 = comb.sub %a, %b : i8
  %2 = comb.mux %0, %a, %1 : i8
  hw.output %2, %slow : i8, i8
}

// CHECK-LABEL: hw.module @two_rewrites_do_not_share_slack(
// CHECK-DAG:  comb.icmp ult %a, %c : i8
// CHECK-DAG:  comb.mux {{.+}} : i8
// CHECK-DAG:  comb.and {{.+}} : i8
// CHECK-NOT:  comb.mux
// CHECK-NOT:  comb.and
// CHECK:      hw.output
hw.module @two_rewrites_do_not_share_slack(in %a : i8, in %b : i8, in %c : i8, in %d : i8, out y : i8, out slow : i8) {
  %x = comb.add %a, %b, %c : i8
  %z = comb.add %x, %d : i8
  %p = comb.add %z, %x : i8
  %slow = comb.xor %p, %z : i8
  %0 = comb.icmp ult %a, %c : i8
  %1 = comb.sub %a, %b : i8
  %2 = comb.mux %0, %a, %1 : i8
  %3 = comb.icmp ult %2, %d : i8
  %4 = comb.sub %2, %d : i8
  %5 = comb.mux %3, %2, %4 : i8
  hw.output %5, %slow : i8, i8
}
