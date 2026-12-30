module \$mul #(
	parameter WIDTH = 9
) (
	input signed [WIDTH-1:0] A, B,
	output signed [2*WIDTH-1:0] Y
);
	generate
		if (WIDTH == 9)
			MULT9 _TECHMAP_REPLACE_ (.A(A), .B(B), .P(Y));
		else
			MULT18 _TECHMAP_REPLACE_ (.A(A), .B(B), .P(Y));
	endgenerate
endmodule
