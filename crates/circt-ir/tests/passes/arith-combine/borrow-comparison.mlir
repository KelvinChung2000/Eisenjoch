// RUN: opt --passes=arith-combine %s | FileCheck %s

// CHECK-LABEL: hw.module @below(
// CHECK:      [[A:%.+]] = comb.concat %false, %a : i1, i8
// CHECK-NEXT: [[B:%.+]] = comb.concat %false, %b : i1, i8
// CHECK-NEXT: [[WIDE:%.+]] = comb.sub [[A]], [[B]] : i9
// CHECK-NEXT: [[D:%.+]] = comb.extract [[WIDE]] from 0 : (i9) -> i8
// CHECK-NEXT: [[BORROW:%.+]] = comb.extract [[WIDE]] from 8 : (i9) -> i1
// CHECK-NEXT: hw.output [[D]], [[BORROW]]
hw.module @below(in %a : i8, in %b : i8, out y : i8, out z : i1, out slow : i8) {
  %slow = comb.mul %a, %b : i8
  %0 = comb.sub %a, %b : i8
  %1 = comb.icmp ult %a, %b : i8
  hw.output %0, %1, %slow : i8, i1, i8
}

// CHECK-LABEL: hw.module @below_swapped(
// CHECK:      [[A:%.+]] = comb.concat %false, %a : i1, i8
// CHECK-NEXT: [[B:%.+]] = comb.concat %false, %b : i1, i8
// CHECK-NEXT: [[WIDE:%.+]] = comb.sub [[A]], [[B]] : i9
// CHECK-NEXT: [[D:%.+]] = comb.extract [[WIDE]] from 0 : (i9) -> i8
// CHECK-NEXT: [[BORROW:%.+]] = comb.extract [[WIDE]] from 8 : (i9) -> i1
// CHECK-NEXT: hw.output [[D]], [[BORROW]]
hw.module @below_swapped(in %a : i8, in %b : i8, out y : i8, out z : i1, out slow : i8) {
  %slow = comb.mul %a, %b : i8
  %0 = comb.sub %a, %b : i8
  %1 = comb.icmp ugt %b, %a : i8
  hw.output %0, %1, %slow : i8, i1, i8
}

// CHECK-LABEL: hw.module @not_below(
// CHECK:      [[A:%.+]] = comb.concat %false, %a : i1, i8
// CHECK-NEXT: [[B:%.+]] = comb.concat %false, %b : i1, i8
// CHECK-NEXT: [[WIDE:%.+]] = comb.sub [[A]], [[B]] : i9
// CHECK-NEXT: [[D:%.+]] = comb.extract [[WIDE]] from 0 : (i9) -> i8
// CHECK-NEXT: [[BORROW:%.+]] = comb.extract [[WIDE]] from 8 : (i9) -> i1
// CHECK:      [[NO_BORROW:%.+]] = comb.xor [[BORROW]], %true : i1
// CHECK-NEXT: hw.output [[D]], [[NO_BORROW]]
hw.module @not_below(in %a : i8, in %b : i8, out y : i8, out z : i1, out slow : i8) {
  %slow = comb.mul %a, %b : i8
  %0 = comb.sub %a, %b : i8
  %1 = comb.icmp uge %a, %b : i8
  hw.output %0, %1, %slow : i8, i1, i8
}

// CHECK-LABEL: hw.module @above(
// CHECK:      [[A:%.+]] = comb.concat %false, %a : i1, i8
// CHECK-NEXT: [[B:%.+]] = comb.concat %false, %b : i1, i8
// CHECK-NEXT: [[WIDE:%.+]] = comb.sub [[A]], [[B]] : i9
// CHECK-NEXT: [[D:%.+]] = comb.extract [[WIDE]] from 0 : (i9) -> i8
// CHECK-NEXT: [[BORROW:%.+]] = comb.extract [[WIDE]] from 8 : (i9) -> i1
// CHECK:      [[NO_BORROW:%.+]] = comb.xor [[BORROW]], %true : i1
// CHECK-NEXT: [[NONZERO:%.+]] = comb.icmp ne [[D]], %c0_i8 : i8
// CHECK-NEXT: [[ABOVE:%.+]] = comb.and [[NO_BORROW]], [[NONZERO]] : i1
// CHECK-NEXT: hw.output [[D]], [[ABOVE]], %{{.+}}
hw.module @above(in %a : i8, in %b : i8, out y : i8, out z : i1, out slow : i8) {
  %slow = comb.mul %a, %b : i8
  %0 = comb.sub %a, %b : i8
  %1 = comb.icmp ugt %a, %b : i8
  hw.output %0, %1, %slow : i8, i1, i8
}

// CHECK-LABEL: hw.module @not_above(
// CHECK:      [[A:%.+]] = comb.concat %false, %a : i1, i8
// CHECK-NEXT: [[B:%.+]] = comb.concat %false, %b : i1, i8
// CHECK-NEXT: [[WIDE:%.+]] = comb.sub [[A]], [[B]] : i9
// CHECK-NEXT: [[D:%.+]] = comb.extract [[WIDE]] from 0 : (i9) -> i8
// CHECK-NEXT: [[BORROW:%.+]] = comb.extract [[WIDE]] from 8 : (i9) -> i1
// CHECK:      [[ZERO:%.+]] = comb.icmp eq [[D]], %c0_i8 : i8
// CHECK-NEXT: [[NOT_ABOVE:%.+]] = comb.or [[BORROW]], [[ZERO]] : i1
// CHECK-NEXT: hw.output [[D]], [[NOT_ABOVE]], %{{.+}}
hw.module @not_above(in %a : i8, in %b : i8, out y : i8, out z : i1, out slow : i8) {
  %slow = comb.mul %a, %b : i8
  %0 = comb.sub %a, %b : i8
  %1 = comb.icmp ule %a, %b : i8
  hw.output %0, %1, %slow : i8, i1, i8
}

// CHECK-LABEL: hw.module @signed_comparison_stays(
// CHECK-NEXT: comb.sub %a, %b : i8
// CHECK-NEXT: comb.icmp slt %a, %b : i8
hw.module @signed_comparison_stays(in %a : i8, in %b : i8, out y : i8, out z : i1) {
  %0 = comb.sub %a, %b : i8
  %1 = comb.icmp slt %a, %b : i8
  hw.output %0, %1 : i8, i1
}
