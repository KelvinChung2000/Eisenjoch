// RUN: opt --technology=../../technologies/xc7 --passes=canonicalize,map-constructions,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @narrow(
// CHECK: comb.add %a, %b : i3
hw.module @narrow(in %a : i3, in %b : i3, out y : i3) {
  %0 = comb.add %a, %b : i3
  hw.output %0 : i3
}

// CHECK-LABEL: hw.module @carry_in(
// CHECK-COUNT-2: hw.instance {{.*}} @"$adder{{[.0-9]*}}"
// CHECK-NOT: hw.instance
// CHECK: hw.output
hw.module @carry_in(in %a : i8, in %b : i8, in %c : i1, out y : i8) {
  %zero = hw.constant 0 : i7
  %carry = comb.concat %zero, %c : i7, i1
  %0 = comb.add %a, %b, %carry : i8
  hw.output %0 : i8
}

// CHECK-LABEL: hw.module @borrow_in(
// CHECK-COUNT-2: hw.instance {{.*}} @"$adder{{[.0-9]*}}"
// CHECK-NOT: hw.instance
// CHECK: hw.output
hw.module @borrow_in(in %a : i8, in %b : i8, in %c : i1, out y : i8) {
  %zero = hw.constant 0 : i7
  %borrow = comb.concat %zero, %c : i7, i1
  %0 = comb.sub %a, %b : i8
  %1 = comb.sub %0, %borrow : i8
  hw.output %1 : i8
}

// CHECK-LABEL: hw.module @zero_extended(
// CHECK-COUNT-2: hw.instance {{.*}} @"$adder{{[.0-9]*}}"
// CHECK-NOT: hw.instance
// CHECK: hw.output
hw.module @zero_extended(in %a : i8, in %b : i8, out y : i12) {
  %zero = hw.constant 0 : i4
  %0 = comb.concat %zero, %a : i4, i8
  %1 = comb.concat %zero, %b : i4, i8
  %2 = comb.add %0, %1 : i12
  hw.output %2 : i12
}

// CHECK-LABEL: hw.module @sign_extended(
// CHECK-COUNT-3: hw.instance {{.*}} @"$adder{{[.0-9]*}}"
// CHECK-NOT: hw.instance
// CHECK: hw.output
hw.module @sign_extended(in %a : i8, in %b : i8, out y : i12) {
  %0 = comb.extract %a from 7 : (i8) -> i1
  %1 = comb.replicate %0 : (i1) -> i4
  %2 = comb.concat %1, %a : i4, i8
  %3 = comb.extract %b from 7 : (i8) -> i1
  %4 = comb.replicate %3 : (i1) -> i4
  %5 = comb.concat %4, %b : i4, i8
  %6 = comb.add %2, %5 : i12
  hw.output %6 : i12
}

// CHECK-LABEL: hw.module @zero_low_bits(
// CHECK-COUNT-2: hw.instance {{.*}} @"$adder{{[.0-9]*}}"
// CHECK-NOT: hw.instance
// CHECK: hw.output
hw.module @zero_low_bits(in %a : i12, in %b : i8, out y : i12) {
  %zero = hw.constant 0 : i4
  %0 = comb.concat %b, %zero : i8, i4
  %1 = comb.add %a, %0 : i12
  hw.output %1 : i12
}

// CHECK-LABEL: hw.module @unused_high_bits(
// CHECK-COUNT-2: hw.instance {{.*}} @"$adder{{[.0-9]*}}"
// CHECK-NOT: hw.instance
// CHECK: hw.output
hw.module @unused_high_bits(in %a : i12, in %b : i12, out y : i6) {
  %0 = comb.add %a, %b : i12
  %1 = comb.extract %0 from 0 : (i12) -> i6
  hw.output %1 : i6
}

// CHECK-LABEL: hw.module @constant(
// CHECK-COUNT-3: hw.instance {{.*}} @"$adder{{[.0-9]*}}"
// CHECK-NOT: hw.instance
// CHECK: hw.output
hw.module @constant(in %a : i12, out y : i12) {
  %0 = hw.constant 500 : i12
  %1 = comb.add %a, %0 : i12
  hw.output %1 : i12
}

// CHECK-LABEL: hw.module @longer_than_the_device(
// CHECK-COUNT-51: hw.instance {{.*}} @"$adder{{[.0-9]*}}"
// CHECK-NOT: hw.instance
// CHECK: hw.output
hw.module @longer_than_the_device(in %a : i204, in %b : i204, out y : i204) {
  %0 = comb.add %a, %b : i204
  hw.output %0 : i204
}

// CHECK-LABEL: hw.module @zero_extended_from_2_bits(
// CHECK-COUNT-1: hw.instance {{.*}} @"$adder{{[.0-9]*}}"
// CHECK-NOT: hw.instance
// CHECK: hw.output
hw.module @zero_extended_from_2_bits(in %a : i2, in %b : i2, out y : i12) {
  %zero = hw.constant 0 : i10
  %0 = comb.concat %zero, %a : i10, i2
  %1 = comb.concat %zero, %b : i10, i2
  %2 = comb.add %0, %1 : i12
  hw.output %2 : i12
}
