/// The sum of two words and a carry. SIGNED_CO is the carry with the complement of both sign
/// bits, which compares signed words. The constants of two symmetric bits are in A.
module \$add #(parameter WIDTH = 1) (
	(* symmetric *) input [WIDTH-1:0] A,
	(* symmetric *) input [WIDTH-1:0] B,
	input CI,
	output [WIDTH-1:0] Y,
	output CO, SIGNED_CO
);
	wire [WIDTH-1:0] sign = 1'b1 << (WIDTH - 1), unused;
	assign {CO, Y} = A + B + CI;
	assign {SIGNED_CO, unused} = (A ^ sign) + (B ^ sign) + CI;
endmodule
