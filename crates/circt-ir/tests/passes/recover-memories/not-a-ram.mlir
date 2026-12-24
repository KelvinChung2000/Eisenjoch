// RUN: opt --passes=recover-memories %s | FileCheck %s

// CHECK-LABEL: hw.module @asynchronous_reset(
// CHECK-NOT:   seq.firmem
// CHECK:       seq.firreg
// CHECK-NOT:   seq.firmem
hw.module @asynchronous_reset(in %clk : !seq.clock, in %rst : i1, in %a : i1, in %b : i1, in %x : i2, in %y : i2, in %d : i8, in %e : i8, out q : i8) {
  %z = hw.aggregate_constant [0 : i8, 0 : i8, 0 : i8, 0 : i8] : !hw.array<4xi8>
  %w = hw.array_inject %m[%x], %d : !hw.array<4xi8>, i2
  %n = comb.mux %a, %w, %m : !hw.array<4xi8>
  %q = hw.array_get %m[%y] : !hw.array<4xi8>, i2
  %m = seq.firreg %n clock %clk reset async %rst, %z : !hw.array<4xi8>
  hw.output %q : i8
}

// CHECK-LABEL: hw.module @synchronous_reset(
// CHECK-NOT:   seq.firmem
// CHECK:       seq.firreg
// CHECK-NOT:   seq.firmem
hw.module @synchronous_reset(in %clk : !seq.clock, in %rst : i1, in %a : i1, in %b : i1, in %x : i2, in %y : i2, in %d : i8, in %e : i8, out q : i8) {
  %z = hw.aggregate_constant [0 : i8, 0 : i8, 0 : i8, 0 : i8] : !hw.array<4xi8>
  %w = hw.array_inject %m[%x], %d : !hw.array<4xi8>, i2
  %n = comb.mux %a, %w, %m : !hw.array<4xi8>
  %q = hw.array_get %m[%y] : !hw.array<4xi8>, i2
  %m = seq.firreg %n clock %clk reset sync %rst, %z : !hw.array<4xi8>
  hw.output %q : i8
}

// CHECK-LABEL: hw.module @synchronous_reset_in_the_next_value(
// CHECK-NOT:   seq.firmem
// CHECK:       seq.firreg
// CHECK-NOT:   seq.firmem
hw.module @synchronous_reset_in_the_next_value(in %clk : !seq.clock, in %rst : i1, in %a : i1, in %b : i1, in %x : i2, in %y : i2, in %d : i8, in %e : i8, out q : i8) {
  %z = hw.aggregate_constant [0 : i8, 0 : i8, 0 : i8, 0 : i8] : !hw.array<4xi8>
  %w = hw.array_inject %m[%x], %d : !hw.array<4xi8>, i2
  %n = comb.mux %a, %w, %m : !hw.array<4xi8>
  %q = hw.array_get %m[%y] : !hw.array<4xi8>, i2
  %s = comb.mux %rst, %z, %n : !hw.array<4xi8>
  %m = seq.firreg %s clock %clk : !hw.array<4xi8>
  hw.output %q : i8
}

// CHECK-LABEL: hw.module @preset(
// CHECK-NOT:   seq.firmem
// CHECK:       seq.firreg
// CHECK-NOT:   seq.firmem
hw.module @preset(in %clk : !seq.clock, in %rst : i1, in %a : i1, in %b : i1, in %x : i2, in %y : i2, in %d : i8, in %e : i8, out q : i8) {
  %w = hw.array_inject %m[%x], %d : !hw.array<4xi8>, i2
  %n = comb.mux %a, %w, %m : !hw.array<4xi8>
  %q = hw.array_get %m[%y] : !hw.array<4xi8>, i2
  %m = seq.firreg %n clock %clk preset 7 : !hw.array<4xi8>
  hw.output %q : i8
}

// CHECK-LABEL: hw.module @write_through_read(
// CHECK-NOT:   seq.firmem
// CHECK:       seq.firreg
// CHECK-NOT:   seq.firmem
hw.module @write_through_read(in %clk : !seq.clock, in %rst : i1, in %a : i1, in %b : i1, in %x : i2, in %y : i2, in %d : i8, in %e : i8, out q : i8) {
  %w = hw.array_inject %m[%x], %d : !hw.array<4xi8>, i2
  %n = comb.mux %a, %w, %m : !hw.array<4xi8>
  %q = hw.array_get %n[%y] : !hw.array<4xi8>, i2
  %r = hw.array_get %m[%y] : !hw.array<4xi8>, i2
  %m = seq.firreg %n clock %clk : !hw.array<4xi8>
  hw.output %q : i8
}

// CHECK-LABEL: hw.module @whole_array_read(
// CHECK-NOT:   seq.firmem
// CHECK:       seq.firreg
// CHECK-NOT:   seq.firmem
hw.module @whole_array_read(in %clk : !seq.clock, in %rst : i1, in %a : i1, in %b : i1, in %x : i2, in %y : i2, in %d : i8, in %e : i8, out q : i8) {
  %w = hw.array_inject %m[%x], %d : !hw.array<4xi8>, i2
  %n = comb.mux %a, %w, %m : !hw.array<4xi8>
  %q = hw.array_get %m[%y] : !hw.array<4xi8>, i2
  %all = hw.bitcast %m : (!hw.array<4xi8>) -> i32
  %m = seq.firreg %n clock %clk : !hw.array<4xi8>
  hw.output %q : i8
}

// CHECK-LABEL: hw.module @next_value_of_another_register(
// CHECK-NOT:   seq.firmem
// CHECK:       seq.firreg
// CHECK-NOT:   seq.firmem
hw.module @next_value_of_another_register(in %clk : !seq.clock, in %rst : i1, in %a : i1, in %b : i1, in %x : i2, in %y : i2, in %d : i8, in %e : i8, out q : i8) {
  %w = hw.array_inject %m[%x], %d : !hw.array<4xi8>, i2
  %n = comb.mux %a, %w, %m : !hw.array<4xi8>
  %q = hw.array_get %m[%y] : !hw.array<4xi8>, i2
  %m = seq.firreg %n clock %clk : !hw.array<4xi8>
  %late = seq.firreg %n clock %clk : !hw.array<4xi8>
  hw.output %q : i8
}

// CHECK-LABEL: hw.module @no_read(
// CHECK-NOT:   seq.firmem
// CHECK:       seq.firreg
// CHECK-NOT:   seq.firmem
hw.module @no_read(in %clk : !seq.clock, in %rst : i1, in %a : i1, in %b : i1, in %x : i2, in %y : i2, in %d : i8, in %e : i8, out q : i8) {
  %w = hw.array_inject %m[%x], %d : !hw.array<4xi8>, i2
  %n = comb.mux %a, %w, %m : !hw.array<4xi8>
  %q = comb.add %d, %e : i8
  %m = seq.firreg %n clock %clk : !hw.array<4xi8>
  hw.output %q : i8
}

// CHECK-LABEL: hw.module @no_write(
// CHECK-NOT:   seq.firmem
// CHECK:       seq.firreg
// CHECK-NOT:   seq.firmem
hw.module @no_write(in %clk : !seq.clock, in %rst : i1, in %a : i1, in %b : i1, in %x : i2, in %y : i2, in %d : i8, in %e : i8, out q : i8) {
  %q = hw.array_get %m[%y] : !hw.array<4xi8>, i2
  %m = seq.firreg %m clock %clk : !hw.array<4xi8>
  hw.output %q : i8
}

// CHECK-LABEL: hw.module @one_word(
// CHECK-NOT:   seq.firmem
// CHECK:       seq.firreg
// CHECK-NOT:   seq.firmem
hw.module @one_word(in %clk : !seq.clock, in %rst : i1, in %a : i1, in %b : i1, in %x : i2, in %y : i2, in %d : i8, in %e : i8, out q : i8) {
  %i = comb.extract %x from 0 : (i2) -> i0
  %n = hw.array_inject %m[%i], %d : !hw.array<1xi8>, i0
  %q = hw.array_get %m[%i] : !hw.array<1xi8>, i0
  %m = seq.firreg %n clock %clk : !hw.array<1xi8>
  hw.output %q : i8
}

// CHECK-LABEL: hw.module @combinational_loop(
// CHECK-NOT:   seq.firmem
// CHECK:       seq.firreg
// CHECK-NOT:   seq.firmem
hw.module @combinational_loop(in %clk : !seq.clock, in %rst : i1, in %a : i1, in %b : i1, in %x : i2, in %y : i2, in %d : i8, in %e : i8, out q : i8) {
  %q = hw.array_get %m[%y] : !hw.array<4xi8>, i2
  %l = comb.mux %a, %l, %m : !hw.array<4xi8>
  %m = seq.firreg %l clock %clk : !hw.array<4xi8>
  hw.output %q : i8
}
