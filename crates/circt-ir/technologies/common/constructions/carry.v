/// The carry out of the sum of two words and a carry. The constants of two symmetric bits are
/// in A.
module \$carry #(parameter WIDTH = 1) (
	(* symmetric *) input [WIDTH-1:0] A,
	(* symmetric *) input [WIDTH-1:0] B,
	input CI,
	output CO
);
	wire [WIDTH-1:0] unused;
	assign {CO, unused} = A + B + CI;
endmodule
