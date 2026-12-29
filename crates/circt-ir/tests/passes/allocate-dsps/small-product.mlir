// RUN: opt --technology=technologies/xc7 --passes=allocate-dsps,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @unsigned(
// CHECK-NOT: comb.mul
// CHECK: hw.output
hw.module @unsigned(in %a : i4, in %b : i3, out y : i7) {
  %a_zeros = hw.constant 0 : i3
  %a_wide = comb.concat %a_zeros, %a : i3, i4
  %b_zeros = hw.constant 0 : i4
  %b_wide = comb.concat %b_zeros, %b : i4, i3
  %product = comb.mul %a_wide, %b_wide : i7
  hw.output %product : i7
}

// CHECK-LABEL: hw.module @signed(
// CHECK-NOT: comb.mul
// CHECK: hw.output
hw.module @signed(in %a : i4, in %b : i4, out y : i8) {
  %a_sign = comb.extract %a from 3 : (i4) -> i1
  %a_signs = comb.replicate %a_sign : (i1) -> i4
  %a_wide = comb.concat %a_signs, %a : i4, i4
  %b_sign = comb.extract %b from 3 : (i4) -> i1
  %b_signs = comb.replicate %b_sign : (i1) -> i4
  %b_wide = comb.concat %b_signs, %b : i4, i4
  %product = comb.mul %a_wide, %b_wide : i8
  hw.output %product : i8
}

// CHECK-LABEL: hw.module @signed_by_odd_width(
// CHECK-NOT: comb.mul
// CHECK: hw.output
hw.module @signed_by_odd_width(in %a : i4, in %b : i3, out y : i7) {
  %a_sign = comb.extract %a from 3 : (i4) -> i1
  %a_signs = comb.replicate %a_sign : (i1) -> i3
  %a_wide = comb.concat %a_signs, %a : i3, i4
  %b_sign = comb.extract %b from 2 : (i3) -> i1
  %b_signs = comb.replicate %b_sign : (i1) -> i4
  %b_wide = comb.concat %b_signs, %b : i4, i3
  %product = comb.mul %a_wide, %b_wide : i7
  hw.output %product : i7
}

// CHECK-LABEL: hw.module @signed_by_unsigned(
// CHECK-NOT: comb.mul
// CHECK: hw.output
hw.module @signed_by_unsigned(in %a : i3, in %b : i3, out y : i6) {
  %a_sign = comb.extract %a from 2 : (i3) -> i1
  %a_signs = comb.replicate %a_sign : (i1) -> i3
  %a_wide = comb.concat %a_signs, %a : i3, i3
  %b_zeros = hw.constant 0 : i3
  %b_wide = comb.concat %b_zeros, %b : i3, i3
  %product = comb.mul %a_wide, %b_wide : i6
  hw.output %product : i6
}

// CHECK-LABEL: hw.module @wide_word(
// CHECK-NOT: comb.mul
// CHECK: hw.output
hw.module @wide_word(in %a : i3, in %b : i4, out y : i12) {
  %a_sign = comb.extract %a from 2 : (i3) -> i1
  %a_signs = comb.replicate %a_sign : (i1) -> i9
  %a_wide = comb.concat %a_signs, %a : i9, i3
  %b_sign = comb.extract %b from 3 : (i4) -> i1
  %b_signs = comb.replicate %b_sign : (i1) -> i8
  %b_wide = comb.concat %b_signs, %b : i8, i4
  %product = comb.mul %a_wide, %b_wide : i12
  hw.output %product : i12
}

// CHECK-LABEL: hw.module @truncated(
// CHECK-NOT: comb.mul
// CHECK: hw.output
hw.module @truncated(in %a : i4, in %b : i4, out y : i4) {
  %product = comb.mul %a, %b : i4
  hw.output %product : i4
}

// CHECK-LABEL: hw.module @one_bit(
// CHECK-NOT: comb.mul
// CHECK: hw.output
hw.module @one_bit(in %a : i5, in %b : i1, out y : i6) {
  %a_zeros = hw.constant 0 : i1
  %a_wide = comb.concat %a_zeros, %a : i1, i5
  %b_zeros = hw.constant 0 : i5
  %b_wide = comb.concat %b_zeros, %b : i5, i1
  %product = comb.mul %a_wide, %b_wide : i6
  hw.output %product : i6
}

// CHECK-LABEL: hw.module @square(
// CHECK-NOT: comb.mul
// CHECK: hw.output
hw.module @square(in %a : i3, out y : i6) {
  %c0_i3 = hw.constant 0 : i3
  %0 = comb.concat %c0_i3, %a : i3, i3
  %1 = comb.mul bin %0, %0 : i6
  hw.output %1 : i6
}

// CHECK-LABEL: hw.module @one_adder_for_two_rows(
// CHECK: comb.add
// CHECK-NOT: comb.add
// CHECK: hw.output
hw.module @one_adder_for_two_rows(in %a : i5, in %b : i3, out y : i8) {
  %a_zeros = hw.constant 0 : i3
  %a_wide = comb.concat %a_zeros, %a : i3, i5
  %b_zeros = hw.constant 0 : i5
  %b_wide = comb.concat %b_zeros, %b : i5, i3
  %product = comb.mul %a_wide, %b_wide : i8
  hw.output %product : i8
}

// CHECK-LABEL: hw.module @even_number_of_rows(
// CHECK-NOT: comb.mul
// CHECK: hw.output
hw.module @even_number_of_rows(in %a : i7, in %b : i7, out y : i7) {
  %product = comb.mul %a, %b : i7
  hw.output %product : i7
}
