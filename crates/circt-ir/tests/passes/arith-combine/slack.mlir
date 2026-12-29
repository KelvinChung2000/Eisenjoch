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

// CHECK-LABEL: hw.module @late_select_near_the_slowest_path(
// CHECK:      [[KEEP:%.+]] = comb.icmp ult %a, %c : i8
// CHECK-NEXT: [[DIFFERENCE:%.+]] = comb.sub %a, %b : i8
// CHECK-NEXT: comb.mux [[KEEP]], %a, [[DIFFERENCE]] : i8
hw.module @late_select_near_the_slowest_path(in %a : i8, in %b : i8, in %c : i8, out y : i8, out slow : i8) {
  %p = comb.add %a, %b : i8
  %q = comb.xor %p, %a : i8
  %r = comb.add %q, %b : i8
  %slow = comb.xor %r, %a : i8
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
hw.module @two_rewrites_do_not_share_slack(in %a : i8, in %b : i8, in %c : i8, in %d : i8, in %e : i32, in %f : i32, out y : i8, out slow : i32) {
  %p0 = comb.add %e, %f : i32
  %q1 = comb.xor %p0, %e : i32
  %p1 = comb.add %q1, %f : i32
  %q2 = comb.xor %p1, %e : i32
  %p2 = comb.add %q2, %f : i32
  %q3 = comb.xor %p2, %e : i32
  %slow = comb.add %q3, %f : i32
  %0 = comb.icmp ult %a, %c : i8
  %1 = comb.sub %a, %b : i8
  %2 = comb.mux %0, %a, %1 : i8
  %3 = comb.icmp ult %2, %d : i8
  %4 = comb.sub %2, %d : i8
  %5 = comb.mux %3, %2, %4 : i8
  hw.output %5, %slow : i8, i32
}

// CHECK-LABEL: hw.module @chain_of_gates_gives_no_slack(
// CHECK:      [[DIFFERENCE:%.+]] = comb.sub %a, %b : i8
// CHECK-NEXT: comb.mux {{.+}}, %a, [[DIFFERENCE]] : i8
hw.module @chain_of_gates_gives_no_slack(in %a : i8, in %b : i8, in %c : i8, in %v : i32, out y : i8, out gate : i1) {
  %v0 = comb.extract %v from 0 : (i32) -> i1
  %v1 = comb.extract %v from 1 : (i32) -> i1
  %v2 = comb.extract %v from 2 : (i32) -> i1
  %v3 = comb.extract %v from 3 : (i32) -> i1
  %v4 = comb.extract %v from 4 : (i32) -> i1
  %v5 = comb.extract %v from 5 : (i32) -> i1
  %v6 = comb.extract %v from 6 : (i32) -> i1
  %v7 = comb.extract %v from 7 : (i32) -> i1
  %v8 = comb.extract %v from 8 : (i32) -> i1
  %v9 = comb.extract %v from 9 : (i32) -> i1
  %v10 = comb.extract %v from 10 : (i32) -> i1
  %v11 = comb.extract %v from 11 : (i32) -> i1
  %v12 = comb.extract %v from 12 : (i32) -> i1
  %v13 = comb.extract %v from 13 : (i32) -> i1
  %v14 = comb.extract %v from 14 : (i32) -> i1
  %v15 = comb.extract %v from 15 : (i32) -> i1
  %v16 = comb.extract %v from 16 : (i32) -> i1
  %v17 = comb.extract %v from 17 : (i32) -> i1
  %v18 = comb.extract %v from 18 : (i32) -> i1
  %v19 = comb.extract %v from 19 : (i32) -> i1
  %v20 = comb.extract %v from 20 : (i32) -> i1
  %v21 = comb.extract %v from 21 : (i32) -> i1
  %v22 = comb.extract %v from 22 : (i32) -> i1
  %v23 = comb.extract %v from 23 : (i32) -> i1
  %v24 = comb.extract %v from 24 : (i32) -> i1
  %g0 = comb.or %v0, %v1 : i1
  %g1 = comb.and %g0, %v2 : i1
  %g2 = comb.or %g1, %v3 : i1
  %g3 = comb.and %g2, %v4 : i1
  %g4 = comb.or %g3, %v5 : i1
  %g5 = comb.and %g4, %v6 : i1
  %g6 = comb.or %g5, %v7 : i1
  %g7 = comb.and %g6, %v8 : i1
  %g8 = comb.or %g7, %v9 : i1
  %g9 = comb.and %g8, %v10 : i1
  %g10 = comb.or %g9, %v11 : i1
  %g11 = comb.and %g10, %v12 : i1
  %g12 = comb.or %g11, %v13 : i1
  %g13 = comb.and %g12, %v14 : i1
  %g14 = comb.or %g13, %v15 : i1
  %g15 = comb.and %g14, %v16 : i1
  %g16 = comb.or %g15, %v17 : i1
  %g17 = comb.and %g16, %v18 : i1
  %g18 = comb.or %g17, %v19 : i1
  %g19 = comb.and %g18, %v20 : i1
  %g20 = comb.or %g19, %v21 : i1
  %g21 = comb.and %g20, %v22 : i1
  %g22 = comb.or %g21, %v23 : i1
  %g23 = comb.and %g22, %v24 : i1
  %0 = comb.icmp ult %a, %c : i8
  %1 = comb.sub %a, %b : i8
  %2 = comb.mux %0, %a, %1 : i8
  hw.output %2, %g23 : i8, i1
}

// CHECK-LABEL: hw.module @sum_of_products_gives_slack(
// CHECK:      [[B:%.+]] = comb.and %b, {{.+}} : i8
// CHECK-NEXT: comb.sub %a, [[B]] : i8
hw.module @sum_of_products_gives_slack(in %a : i8, in %b : i8, in %c : i8, in %p : i16, in %q : i16, in %r : i16, out y : i8, out sum : i16) {
  %pq = comb.mul %p, %q : i16
  %qr = comb.mul %q, %r : i16
  %pr = comb.mul %p, %r : i16
  %sum = comb.add %pq, %qr, %pr : i16
  %0 = comb.icmp ult %a, %c : i8
  %1 = comb.sub %a, %b : i8
  %2 = comb.mux %0, %a, %1 : i8
  hw.output %2, %sum : i8, i16
}
