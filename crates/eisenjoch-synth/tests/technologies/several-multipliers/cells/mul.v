module \$mul #(
	parameter WIDTH = 9
) (
	input signed [WIDTH-1:0] A, B,
	output signed [2*WIDTH-1:0] Y
);
	assign Y = A * B;
endmodule
