// RUN: opt --passes=arith-combine %s | FileCheck %s

// CHECK-LABEL: hw.module @eq_3(
// CHECK:      [[D:%.+]] = comb.sub %a, %b : i8
// CHECK-NOT: comb.sub
// CHECK:      comb.icmp eq [[D]], %c-3_i8 : i8
hw.module @eq_3(in %a : i8, in %b : i8, out y : i8, out z : i1) {
  %k = hw.constant 3 : i8
  %0 = comb.sub %a, %b : i8
  %1 = comb.sub %b, %a : i8
  %2 = comb.icmp eq %1, %k : i8
  hw.output %0, %2 : i8, i1
}

// CHECK-LABEL: hw.module @ne_0(
// CHECK:      [[D:%.+]] = comb.sub %a, %b : i8
// CHECK-NOT: comb.sub
// CHECK:      comb.icmp ne [[D]], %c0_i8 : i8
hw.module @ne_0(in %a : i8, in %b : i8, out y : i8, out z : i1) {
  %k = hw.constant 0 : i8
  %0 = comb.sub %a, %b : i8
  %1 = comb.sub %b, %a : i8
  %2 = comb.icmp ne %1, %k : i8
  hw.output %0, %2 : i8, i1
}

// CHECK-LABEL: hw.module @ult_10(
// CHECK:      [[D:%.+]] = comb.sub %a, %b : i8
// CHECK-NOT: comb.sub
// CHECK:      [[ZERO:%.+]] = comb.icmp eq [[D]], %c0_i8 : i8
// CHECK-NEXT: [[ABOVE:%.+]] = comb.icmp ugt [[D]], %c-10_i8 : i8
// CHECK-NEXT: comb.or [[ZERO]], [[ABOVE]] : i1
hw.module @ult_10(in %a : i8, in %b : i8, out y : i8, out z : i1, out slow : i8) {
  %slow = comb.mul %a, %b : i8
  %k = hw.constant 10 : i8
  %0 = comb.sub %a, %b : i8
  %1 = comb.sub %b, %a : i8
  %2 = comb.icmp ult %1, %k : i8
  hw.output %0, %2, %slow : i8, i1, i8
}

// CHECK-LABEL: hw.module @ult_0(
// CHECK:      [[D:%.+]] = comb.sub %a, %b : i8
// CHECK-NOT: comb.sub
// CHECK:      hw.output [[D]], %false
hw.module @ult_0(in %a : i8, in %b : i8, out y : i8, out z : i1) {
  %k = hw.constant 0 : i8
  %0 = comb.sub %a, %b : i8
  %1 = comb.sub %b, %a : i8
  %2 = comb.icmp ult %1, %k : i8
  hw.output %0, %2 : i8, i1
}

// CHECK-LABEL: hw.module @ult_1(
// CHECK:      [[D:%.+]] = comb.sub %a, %b : i8
// CHECK-NOT: comb.sub
// CHECK:      comb.icmp eq [[D]], %c0_i8 : i8
hw.module @ult_1(in %a : i8, in %b : i8, out y : i8, out z : i1) {
  %k = hw.constant 1 : i8
  %0 = comb.sub %a, %b : i8
  %1 = comb.sub %b, %a : i8
  %2 = comb.icmp ult %1, %k : i8
  hw.output %0, %2 : i8, i1
}

// CHECK-LABEL: hw.module @ule_minus_1(
// CHECK:      [[D:%.+]] = comb.sub %a, %b : i8
// CHECK-NOT: comb.sub
// CHECK:      hw.output [[D]], %true
hw.module @ule_minus_1(in %a : i8, in %b : i8, out y : i8, out z : i1) {
  %k = hw.constant -1 : i8
  %0 = comb.sub %a, %b : i8
  %1 = comb.sub %b, %a : i8
  %2 = comb.icmp ule %1, %k : i8
  hw.output %0, %2 : i8, i1
}

// CHECK-LABEL: hw.module @ule_9(
// CHECK:      [[D:%.+]] = comb.sub %a, %b : i8
// CHECK-NOT: comb.sub
// CHECK:      comb.icmp ugt [[D]], %c-10_i8 : i8
hw.module @ule_9(in %a : i8, in %b : i8, out y : i8, out z : i1, out slow : i8) {
  %slow = comb.mul %a, %b : i8
  %k = hw.constant 9 : i8
  %0 = comb.sub %a, %b : i8
  %1 = comb.sub %b, %a : i8
  %2 = comb.icmp ule %1, %k : i8
  hw.output %0, %2, %slow : i8, i1, i8
}

// CHECK-LABEL: hw.module @uge_10(
// CHECK:      [[D:%.+]] = comb.sub %a, %b : i8
// CHECK-NOT: comb.sub
// CHECK:      [[NONZERO:%.+]] = comb.icmp ne [[D]], %c0_i8 : i8
// CHECK-NEXT: [[NOT_ABOVE:%.+]] = comb.icmp ule [[D]], %c-10_i8 : i8
// CHECK-NEXT: comb.and [[NONZERO]], [[NOT_ABOVE]] : i1
hw.module @uge_10(in %a : i8, in %b : i8, out y : i8, out z : i1, out slow : i8) {
  %slow = comb.mul %a, %b : i8
  %k = hw.constant 10 : i8
  %0 = comb.sub %a, %b : i8
  %1 = comb.sub %b, %a : i8
  %2 = comb.icmp uge %1, %k : i8
  hw.output %0, %2, %slow : i8, i1, i8
}

// CHECK-LABEL: hw.module @ugt_0(
// CHECK:      [[D:%.+]] = comb.sub %a, %b : i8
// CHECK-NOT: comb.sub
// CHECK:      comb.icmp ne [[D]], %c0_i8 : i8
hw.module @ugt_0(in %a : i8, in %b : i8, out y : i8, out z : i1) {
  %k = hw.constant 0 : i8
  %0 = comb.sub %a, %b : i8
  %1 = comb.sub %b, %a : i8
  %2 = comb.icmp ugt %1, %k : i8
  hw.output %0, %2 : i8, i1
}

// CHECK-LABEL: hw.module @ugt_minus_1(
// CHECK:      [[D:%.+]] = comb.sub %a, %b : i8
// CHECK-NOT: comb.sub
// CHECK:      hw.output [[D]], %false
hw.module @ugt_minus_1(in %a : i8, in %b : i8, out y : i8, out z : i1) {
  %k = hw.constant -1 : i8
  %0 = comb.sub %a, %b : i8
  %1 = comb.sub %b, %a : i8
  %2 = comb.icmp ugt %1, %k : i8
  hw.output %0, %2 : i8, i1
}

// CHECK-LABEL: hw.module @another_use_stays(
// CHECK:      comb.sub %a, %b : i8
// CHECK-NEXT: [[MIRROR:%.+]] = comb.sub %b, %a : i8
// CHECK-NEXT: comb.icmp ult [[MIRROR]], %c10_i8 : i8
hw.module @another_use_stays(in %a : i8, in %b : i8, out x : i8, out y : i8, out z : i1) {
  %k = hw.constant 10 : i8
  %0 = comb.sub %a, %b : i8
  %1 = comb.sub %b, %a : i8
  %2 = comb.icmp ult %1, %k : i8
  hw.output %0, %1, %2 : i8, i8, i1
}

// CHECK-LABEL: hw.module @the_difference_with_the_borrow_survives(
// CHECK:      [[B:%.+]] = comb.concat %false, %b : i1, i8
// CHECK-NEXT: [[A:%.+]] = comb.concat %false, %a : i1, i8
// CHECK-NEXT: [[WIDE:%.+]] = comb.sub [[B]], [[A]] : i9
// CHECK-NEXT: comb.extract [[WIDE]] from 0 : (i9) -> i8
// CHECK-NEXT: [[GREATER:%.+]] = comb.extract [[WIDE]] from 8 : (i9) -> i1
// CHECK-NOT:  comb.sub
// CHECK:      hw.output {{.+}}, [[GREATER]],
hw.module @the_difference_with_the_borrow_survives(in %a : i8, in %b : i8, out y : i1, out z : i1, out l : i1, out slow : i8) {
  %slow = comb.mul %a, %b : i8
  %k = hw.constant 10 : i8
  %0 = comb.sub %a, %b : i8
  %1 = comb.sub %b, %a : i8
  %2 = comb.icmp ult %0, %k : i8
  %3 = comb.icmp ult %1, %k : i8
  %4 = comb.icmp ugt %a, %b : i8
  hw.output %2, %3, %4, %slow : i1, i1, i1, i8
}
