module \$mul_add_27x18 (
	input [1:0] ADDEND,
	input signed [26:0] A,
	input signed [17:0] B,
	input signed [47:0] C, CASCADE_IN,
	output signed [47:0] Y, CASCADE_OUT
);
	reg signed [47:0] addend;
	always @(*)
		case (ADDEND)
			0: addend = 0;
			1: addend = C;
			2: addend = CASCADE_IN;
			default: addend = CASCADE_IN >>> 17;
		endcase
	assign Y = A * B + addend;
	assign CASCADE_OUT = Y;
endmodule
