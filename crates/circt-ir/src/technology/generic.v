(* blackbox *) module \$lut #(parameter WIDTH = 0, LUT = 0) (input [WIDTH-1:0] A, output Y); endmodule

module \$pos #(parameter A_SIGNED = 0, A_WIDTH = 1, Y_WIDTH = 1) (
  input [A_WIDTH-1:0] A,
  output [Y_WIDTH-1:0] Y
);
  generate
    if (A_SIGNED) assign Y = $signed(A);
    else assign Y = A;
  endgenerate
endmodule

module \$_NOT_ (input A, output Y); assign Y = ~A; endmodule
module \$_AND_ (input A, B, output Y); assign Y = A & B; endmodule
module \$_OR_ (input A, B, output Y); assign Y = A | B; endmodule
module \$_XOR_ (input A, B, output Y); assign Y = A ^ B; endmodule
module \$_MUX_ (input A, B, S, output Y); assign Y = S ? B : A; endmodule
